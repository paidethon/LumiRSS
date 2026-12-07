//! Declarative site capture: curated catalog templates, CSS selector guards,
//! heuristic rule synthesis, and bounded HTML / JSON-LD extraction.
//!
//! DOM walks use an explicit heap stack. Selector matching never runs until the
//! document is inside [`MAX_CAPTURE_DOM_DEPTH`] and [`MAX_CAPTURE_DOM_NODES`].

use std::collections::HashSet;
use std::ops::Deref;

use scraper::{ElementRef, Html, Node, Selector};
use serde_json::Value;
use sha2::{Digest, Sha256};
use url::Url;

use crate::coordinates::normalize_plain_text;
use crate::db::user::CandidateFeedDocument;
use crate::error::{ErrorCode, LumiError, LumiResult};
use crate::feed::{
    classify_media_kind, compute_feed_content_hash_v2, deterministic_document_id,
    normalize_feed_url, parse_flexible_timestamp_ms, sanitize_media_url,
};
use crate::models::{
    MediaAttachment, PreviewCaptureItem, SiteCaptureRule, SiteCatalogEntry, ViewMode,
};
use crate::readability::{clean_html_fragment, make_excerpt, sanitize_link_url};

pub const MAX_CAPTURE_DOM_DEPTH: usize = 128;
pub const MAX_CAPTURE_DOM_NODES: usize = 50_000;
pub const MAX_CAPTURE_ITEMS: usize = 100;
pub const MAX_CAPTURE_TOTAL_BYTES: usize = 2 * 1024 * 1024;

const MAX_TITLE_CHARS: usize = 512;
const MAX_AUTHOR_CHARS: usize = 256;
const MAX_SUMMARY_BYTES: usize = 4096;
const MAX_CONTENT_HTML_BYTES: usize = 128 * 1024;
const MAX_ATTACHMENTS_PER_ITEM: usize = 32;
const MAX_JSON_LD_BLOCKS: usize = 16;
const MAX_JSON_LD_BLOCK_BYTES: usize = 256 * 1024;
const MAX_SELECTOR_BYTES: usize = 256;
const MAX_SELECTOR_BRANCHES: usize = 8;
const MAX_SELECTOR_COMBINATORS: usize = 8;
const MAX_LOGICAL_PSEUDOS: usize = 2;
const MAX_URL_LEN: usize = 2048;
const MAX_FIELD_TEXT_BYTES: usize = 16 * 1024;
const MAX_TEXT_NODES: usize = 4_000;
const MAX_HEURISTIC_SCAN: usize = 1_000;
const MAX_JSON_WALK_STEPS: usize = 2_000;
const MAX_JSON_WALK_DEPTH: usize = 8;
const DOM_LIMIT_MESSAGE: &str = "HTML DOM exceeded safe depth or node limit";

const HEURISTIC_CONTAINERS: &[&str] = &[
    "article",
    "main li",
    ".post",
    ".story",
    ".entry",
    ".feed-item",
    ".gallery-item",
];

const SOCIAL_ATTRS: &[&str] = &[
    "data-comment-id",
    "data-comment",
    "data-reply-to",
    "data-reply",
    "data-parent-id",
    "data-parent",
];

const PARENT_ATTRS: &[&str] = &[
    "data-parent-id",
    "data-reply-to",
    "data-parent",
    "data-comment-parent",
];

#[derive(Debug, Clone)]
pub struct CaptureExecutionOutput {
    pub page_title: Option<String>,
    pub candidates: Vec<CandidateFeedDocument>,
    pub preview_items: Vec<PreviewCaptureItem>,
}

#[derive(Debug, Clone)]
struct DraftItem {
    title: String,
    canonical_url: Option<String>,
    author: Option<String>,
    summary: Option<String>,
    raw_html: String,
    published_raw: Option<String>,
    attachments: Vec<MediaAttachment>,
    parent_ref: Option<String>,
}

struct CompiledSelectors {
    item: Option<Selector>,
    title: Option<Selector>,
    link: Option<Selector>,
    summary: Option<Selector>,
    content: Option<Selector>,
    author: Option<Selector>,
    published: Option<Selector>,
    image: Option<Selector>,
    media: Option<Selector>,
    thread_parent: Option<Selector>,
    fallback_title: Option<Selector>,
    fallback_link: Option<Selector>,
}

struct SelectorScan {
    branches: usize,
    combinators: usize,
    has_pseudo: bool,
    nth_of: bool,
    logical_pseudos: usize,
    unbalanced: bool,
}

#[derive(Default)]
struct ItemSignals {
    anchor: bool,
    heading: bool,
    paragraph: bool,
    author: bool,
    time: bool,
    datetime: bool,
    image: bool,
    media: bool,
    social: bool,
    parent: bool,
}

struct ContainerScore {
    selector: &'static str,
    count: usize,
    image_items: usize,
    paragraph_items: usize,
    social_items: usize,
    signals: ItemSignals,
}

struct AcceptState<'a> {
    base: &'a Url,
    source_id: &'a str,
    fetched_at_ms: i64,
    limit: usize,
    seen_ids: &'a mut HashSet<String>,
    accumulated: &'a mut usize,
    output: &'a mut CaptureExecutionOutput,
}

struct MediaMeta {
    mime_type: Option<String>,
    title: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
}

pub fn list_site_catalog() -> Vec<SiteCatalogEntry> {
    vec![
        catalog_entry(
            "hackernews",
            "Hacker News",
            "news.ycombinator.com",
            "Front-page stories from Hacker News.",
            ViewMode::Social,
            {
                let mut rule = blank_rule("https://news.ycombinator.com/", "tr.athing");
                rule.title_selector = Some(".titleline > a".to_string());
                rule.link_selector = Some(".titleline > a".to_string());
                rule.link_attr = Some("href".to_string());
                rule
            },
        ),
        catalog_entry(
            "lobsters",
            "Lobsters",
            "lobste.rs",
            "Story list from Lobsters.",
            ViewMode::Social,
            {
                let mut rule = blank_rule("https://lobste.rs/", "li.story");
                rule.title_selector = Some(".u-url".to_string());
                rule.link_selector = Some(".u-url".to_string());
                rule.link_attr = Some("href".to_string());
                rule.author_selector = Some(".u-author".to_string());
                rule.published_selector = Some("time".to_string());
                rule.published_attr = Some("datetime".to_string());
                rule
            },
        ),
        catalog_entry(
            "github-trending",
            "GitHub Trending",
            "github.com",
            "Trending repositories on GitHub.",
            ViewMode::Article,
            {
                let mut rule = blank_rule("https://github.com/trending", "article.Box-row");
                rule.title_selector = Some("h2 a".to_string());
                rule.link_selector = Some("h2 a".to_string());
                rule.link_attr = Some("href".to_string());
                rule.summary_selector = Some("p".to_string());
                rule
            },
        ),
        catalog_entry(
            "arxiv-recent",
            "arXiv Recent",
            "arxiv.org",
            "Recent arXiv listings and article pages.",
            ViewMode::Article,
            {
                let mut rule = blank_rule(
                    "https://arxiv.org/list/cs/recent",
                    "dl#articles dt, article",
                );
                rule.title_selector = Some("a, .list-title".to_string());
                rule.link_selector = Some("a".to_string());
                rule.link_attr = Some("href".to_string());
                rule.author_selector = Some(".list-authors".to_string());
                rule
            },
        ),
        catalog_entry(
            "generic-photo-gallery",
            "Photo Gallery",
            "*",
            "Figures, gallery tiles, and image articles.",
            ViewMode::Gallery,
            {
                let mut rule = blank_rule("https://example.com/", "figure, .gallery-item, article");
                rule.title_selector = Some("figcaption, img".to_string());
                rule.link_selector = Some("a".to_string());
                rule.link_attr = Some("href".to_string());
                rule.image_selector = Some("img".to_string());
                rule
            },
        ),
        catalog_entry(
            "generic-forum-thread",
            "Forum Thread",
            "*",
            "Comments, posts, and threaded replies.",
            ViewMode::Social,
            {
                let mut rule = blank_rule(
                    "https://example.com/",
                    ".comment, .post, [data-comment-id], article",
                );
                rule.title_selector = Some(".comment-title, h2, h3, .title".to_string());
                rule.link_selector = Some("a".to_string());
                rule.link_attr = Some("href".to_string());
                rule.author_selector = Some(".author, .username".to_string());
                rule.content_selector = Some(".comment-body, .post-body, .message".to_string());
                rule.thread_parent_selector =
                    Some("[data-parent-id], [data-reply-to], [data-parent]".to_string());
                rule
            },
        ),
    ]
}

pub fn match_site_catalog(site_url: &Url) -> Vec<SiteCatalogEntry> {
    let Some(host) = site_url.host_str() else {
        return Vec::new();
    };
    let list_url = site_url.to_string();
    list_site_catalog()
        .into_iter()
        .filter(|entry| host_matches_domain(host, &entry.domain_pattern))
        .map(|mut entry| {
            entry.default_rule.list_url = list_url.clone();
            entry
        })
        .collect()
}

pub fn validate_capture_rule(rule: &SiteCaptureRule) -> LumiResult<()> {
    normalize_feed_url(&rule.list_url)?;
    if !(1..=100).contains(&rule.max_items) {
        return Err(validation_failed(
            "Capture rule max_items must be between 1 and 100",
        ));
    }

    let item_selector = rule.item_selector.trim();
    if item_selector.is_empty() {
        if !rule.use_json_ld {
            return Err(validation_failed(
                "Capture rule item_selector is required unless JSON-LD extraction is enabled",
            ));
        }
    } else {
        validate_selector(&rule.item_selector)?;
    }

    for value in [
        &rule.title_selector,
        &rule.link_selector,
        &rule.summary_selector,
        &rule.content_selector,
        &rule.author_selector,
        &rule.published_selector,
        &rule.image_selector,
        &rule.media_selector,
        &rule.thread_parent_selector,
    ]
    .into_iter()
    .flatten()
    {
        validate_selector(value)?;
    }

    for value in [
        &rule.title_attr,
        &rule.link_attr,
        &rule.summary_attr,
        &rule.author_attr,
        &rule.published_attr,
        &rule.image_attr,
        &rule.media_attr,
        &rule.thread_parent_attr,
    ]
    .into_iter()
    .flatten()
    {
        validate_attr_name(value)?;
    }
    Ok(())
}

pub fn synthesize_heuristic_capture_rule(
    raw_html: &str,
    page_url: &Url,
) -> Option<(SiteCaptureRule, usize, ViewMode)> {
    let doc = Html::parse_document(raw_html);
    enforce_dom_budget(&doc).ok()?;
    let list_url = normalize_feed_url(page_url.as_str()).ok()?;

    let mut best: Option<ContainerScore> = None;
    for selector in HEURISTIC_CONTAINERS {
        let Some(scored) = score_container(&doc, selector) else {
            continue;
        };
        if scored.count < 2 {
            continue;
        }
        let replace = match &best {
            None => true,
            Some(current) => scored.count > current.count,
        };
        if replace {
            best = Some(scored);
        }
    }
    let best = best?;
    let view_mode = infer_view_mode(best.selector, &best);
    let rule = rule_from_signals(&list_url, &best, page_has_json_ld(&doc));
    Some((rule, best.count, view_mode))
}

pub fn execute_capture_rule(
    raw_html: &str,
    page_url: &Url,
    rule: &SiteCaptureRule,
    source_id: &str,
    fetched_at_ms: i64,
) -> LumiResult<CaptureExecutionOutput> {
    validate_capture_rule(rule)?;
    let doc = Html::parse_document(raw_html);
    enforce_dom_budget(&doc)?;
    let base = resolve_document_base(&doc, page_url);
    let selectors = compile_selectors(rule)?;
    let limit = usize::try_from(rule.max_items.clamp(1, 100)).unwrap_or(MAX_CAPTURE_ITEMS);
    let limit = limit.min(MAX_CAPTURE_ITEMS);

    let mut output = CaptureExecutionOutput {
        page_title: extract_page_title(&doc),
        candidates: Vec::new(),
        preview_items: Vec::new(),
    };
    let mut seen_ids = HashSet::new();
    let mut accumulated = 0usize;
    {
        let mut state = AcceptState {
            base: &base,
            source_id,
            fetched_at_ms,
            limit,
            seen_ids: &mut seen_ids,
            accumulated: &mut accumulated,
            output: &mut output,
        };
        let mut stopped = false;
        if rule.use_json_ld {
            for draft in extract_json_ld_items(&doc, &base, limit) {
                if !accept_draft(draft, &mut state) {
                    stopped = true;
                    break;
                }
            }
        }
        if !stopped {
            collect_css_items(&doc, rule, &selectors, &mut state);
        }
    }

    Ok(output)
}

fn catalog_entry(
    id: &str,
    name: &str,
    domain_pattern: &str,
    description: &str,
    recommended_view_mode: ViewMode,
    default_rule: SiteCaptureRule,
) -> SiteCatalogEntry {
    SiteCatalogEntry {
        id: id.to_string(),
        name: name.to_string(),
        domain_pattern: domain_pattern.to_string(),
        description: description.to_string(),
        recommended_view_mode,
        default_rule,
    }
}

fn blank_rule(list_url: &str, item_selector: &str) -> SiteCaptureRule {
    SiteCaptureRule {
        list_url: list_url.to_string(),
        item_selector: item_selector.to_string(),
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
        use_json_ld: false,
        max_items: 30,
    }
}

fn host_matches_domain(host: &str, pattern: &str) -> bool {
    let pattern = pattern.trim().trim_start_matches("*.").to_ascii_lowercase();
    if pattern.is_empty() || pattern == "*" {
        return false;
    }
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    host == pattern || host.ends_with(&format!(".{pattern}"))
}

fn validate_selector(raw: &str) -> LumiResult<()> {
    if raw.chars().any(|ch| ch.is_control() || ch == '\\') {
        return Err(validation_failed(
            "CSS selector must not contain escapes or control characters",
        ));
    }
    if raw.contains("/*") || raw.contains("*/") {
        return Err(validation_failed("CSS selector must not contain comments"));
    }
    if raw.len() > MAX_SELECTOR_BYTES {
        return Err(validation_failed(
            "CSS selector must be between 1 and 256 bytes",
        ));
    }
    let selector = raw.trim();
    if selector.is_empty() || selector.len() > MAX_SELECTOR_BYTES {
        return Err(validation_failed(
            "CSS selector must be between 1 and 256 bytes",
        ));
    }
    let scan = scan_selector(selector);
    if scan.has_pseudo {
        return Err(validation_failed("CSS selector must not use :has()"));
    }
    if scan.nth_of {
        return Err(validation_failed(
            "CSS selector must not use the :nth- of syntax",
        ));
    }
    if scan.logical_pseudos > MAX_LOGICAL_PSEUDOS {
        return Err(validation_failed(
            "CSS selector may use :is(), :not(), or :where() at most twice",
        ));
    }
    if scan.branches > MAX_SELECTOR_BRANCHES {
        return Err(validation_failed(
            "CSS selector has too many comma-separated branches",
        ));
    }
    if scan.combinators > MAX_SELECTOR_COMBINATORS {
        return Err(validation_failed("CSS selector has too many combinators"));
    }
    if scan.unbalanced {
        return Err(validation_failed(
            "CSS selector is invalid: unbalanced delimiters or unclosed string",
        ));
    }
    parse_selector(selector)?;
    Ok(())
}

fn validate_attr_name(raw: &str) -> LumiResult<()> {
    if raw.chars().any(|ch| ch.is_control()) {
        return Err(validation_failed(
            "Attribute name contains control characters",
        ));
    }
    let name = raw.trim();
    if !is_valid_attr_name(name) {
        return Err(validation_failed(
            "Attribute name must match ^[A-Za-z_:][A-Za-z0-9_.:-]{0,63}$",
        ));
    }
    Ok(())
}

fn is_valid_attr_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_' || first == ':') {
        return false;
    }
    let mut len = 1usize;
    for ch in chars {
        if !(ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | ':' | '-')) {
            return false;
        }
        len += 1;
        if len > 64 {
            return false;
        }
    }
    true
}

fn scan_selector(selector: &str) -> SelectorScan {
    let lower = selector.to_ascii_lowercase();
    let chars: Vec<char> = lower.chars().collect();
    let mut index = 0usize;
    let mut paren = 0i32;
    let mut bracket = 0i32;
    let mut commas = 0usize;
    let mut combinators = 0usize;
    let mut saw_token = false;
    let mut pending_space = false;
    let mut has_pseudo = false;
    let mut nth_of = false;
    let mut logical_pseudos = 0usize;
    let mut unbalanced = false;

    while index < chars.len() {
        let ch = chars[index];
        if ch == '"' || ch == '\'' {
            index += 1;
            let mut closed = false;
            while index < chars.len() {
                if chars[index] == '\\' {
                    index = index.saturating_add(2);
                    continue;
                }
                if chars[index] == ch {
                    closed = true;
                    index += 1;
                    break;
                }
                index += 1;
            }
            if !closed {
                unbalanced = true;
            }
            saw_token = true;
            pending_space = false;
            continue;
        }
        if ch == '[' {
            bracket += 1;
            saw_token = true;
            pending_space = false;
            index += 1;
            continue;
        }
        if ch == ']' {
            if bracket > 0 {
                bracket -= 1;
            } else {
                unbalanced = true;
            }
            index += 1;
            continue;
        }
        if bracket > 0 {
            index += 1;
            continue;
        }
        if ch == '(' {
            paren += 1;
            saw_token = true;
            pending_space = false;
            index += 1;
            continue;
        }
        if ch == ')' {
            if paren > 0 {
                paren -= 1;
            } else {
                unbalanced = true;
            }
            index += 1;
            continue;
        }
        if ch == ',' {
            commas += 1;
            saw_token = false;
            pending_space = false;
            index += 1;
            continue;
        }
        if matches!(ch, '>' | '+' | '~') {
            combinators += 1;
            pending_space = false;
            saw_token = false;
            index += 1;
            continue;
        }
        if ch.is_whitespace() {
            if saw_token {
                pending_space = true;
            }
            index += 1;
            continue;
        }
        if pending_space {
            combinators += 1;
            pending_space = false;
        }
        if ch == ':' {
            if functional_pseudo(&chars, index, ":has") {
                has_pseudo = true;
            }
            if nth_arg_contains_of(&chars, index) {
                nth_of = true;
            }
            if functional_pseudo(&chars, index, ":is")
                || functional_pseudo(&chars, index, ":not")
                || functional_pseudo(&chars, index, ":where")
            {
                logical_pseudos += 1;
            }
        }
        saw_token = true;
        index += 1;
    }

    SelectorScan {
        branches: commas + 1,
        combinators,
        has_pseudo,
        nth_of,
        logical_pseudos,
        unbalanced: unbalanced || bracket != 0 || paren != 0,
    }
}

fn functional_pseudo(chars: &[char], index: usize, name: &str) -> bool {
    if !ascii_prefix(chars, index, name) {
        return false;
    }
    let mut cursor = index + name.chars().count();
    while cursor < chars.len() && chars[cursor].is_whitespace() {
        cursor += 1;
    }
    chars.get(cursor) == Some(&'(')
}

fn nth_arg_contains_of(chars: &[char], index: usize) -> bool {
    if !ascii_prefix(chars, index, ":nth-") {
        return false;
    }
    let Some(rel) = chars[index..].iter().position(|ch| *ch == '(') else {
        return false;
    };
    let start = index + rel;
    let mut depth = 0i32;
    let mut arg = String::new();
    for ch in &chars[start..] {
        if *ch == '(' {
            depth += 1;
            if depth > 1 {
                arg.push(*ch);
            }
            continue;
        }
        if *ch == ')' {
            depth -= 1;
            if depth == 0 {
                break;
            }
            arg.push(*ch);
            continue;
        }
        if depth >= 1 {
            arg.push(*ch);
        }
    }
    arg.contains(" of ")
}

fn ascii_prefix(chars: &[char], index: usize, prefix: &str) -> bool {
    prefix
        .chars()
        .enumerate()
        .all(|(offset, ch)| chars.get(index + offset) == Some(&ch))
}

fn parse_selector(selector: &str) -> LumiResult<Selector> {
    Selector::parse(selector)
        .map_err(|err| validation_failed(format!("CSS selector is invalid: {err}")))
}

fn validation_failed(message: impl Into<String>) -> LumiError {
    LumiError::new(ErrorCode::ValidationFailed, message)
}

fn dom_limit_error() -> LumiError {
    LumiError::new(ErrorCode::ParseFailed, DOM_LIMIT_MESSAGE)
}

fn enforce_dom_budget(doc: &Html) -> LumiResult<()> {
    let mut stack = Vec::new();
    stack.push((doc.tree.root(), 1usize));
    let mut nodes = 0usize;
    while let Some((node, depth)) = stack.pop() {
        nodes = nodes.saturating_add(1);
        if depth > MAX_CAPTURE_DOM_DEPTH || nodes > MAX_CAPTURE_DOM_NODES {
            return Err(dom_limit_error());
        }
        let child_depth = depth.saturating_add(1);
        for child in node.children() {
            stack.push((child, child_depth));
        }
    }
    Ok(())
}

fn resolve_document_base(doc: &Html, page_url: &Url) -> Url {
    let Ok(selector) = Selector::parse("base[href]") else {
        return page_url.clone();
    };
    let Some(element) = doc.select(&selector).next() else {
        return page_url.clone();
    };
    let Some(href) = element
        .attr("href")
        .map(str::trim)
        .filter(|href| !href.is_empty())
    else {
        return page_url.clone();
    };
    if let Ok(absolute) = Url::parse(href) {
        if matches!(absolute.scheme(), "http" | "https") {
            return absolute;
        }
        return page_url.clone();
    }
    if let Ok(joined) = page_url.join(href) {
        if matches!(joined.scheme(), "http" | "https") {
            return joined;
        }
    }
    page_url.clone()
}

fn extract_page_title(doc: &Html) -> Option<String> {
    if let Ok(selector) = Selector::parse("meta[property='og:title'], meta[name='twitter:title']") {
        for element in doc.select(&selector) {
            if let Some(content) = element.attr("content") {
                let normalized = normalize_plain_text(content);
                if !normalized.is_empty() {
                    return Some(truncate_chars(&normalized, MAX_TITLE_CHARS));
                }
            }
        }
    }
    if let Ok(selector) = Selector::parse("title") {
        if let Some(element) = doc.select(&selector).next() {
            let normalized = visible_text(element);
            if !normalized.is_empty() {
                return Some(truncate_chars(&normalized, MAX_TITLE_CHARS));
            }
        }
    }
    None
}

fn page_has_json_ld(doc: &Html) -> bool {
    let Ok(selector) = Selector::parse("script") else {
        return false;
    };
    doc.select(&selector).any(|element| {
        is_json_ld_script(element) && !element.text().collect::<String>().trim().is_empty()
    })
}

fn compile_selectors(rule: &SiteCaptureRule) -> LumiResult<CompiledSelectors> {
    Ok(CompiledSelectors {
        item: compile_optional_str(&rule.item_selector)?,
        title: compile_optional(&rule.title_selector)?,
        link: compile_optional(&rule.link_selector)?,
        summary: compile_optional(&rule.summary_selector)?,
        content: compile_optional(&rule.content_selector)?,
        author: compile_optional(&rule.author_selector)?,
        published: compile_optional(&rule.published_selector)?,
        image: compile_optional(&rule.image_selector)?,
        media: compile_optional(&rule.media_selector)?,
        thread_parent: compile_optional(&rule.thread_parent_selector)?,
        fallback_title: Selector::parse("h1, h2, h3, h4, .title").ok(),
        fallback_link: Selector::parse("a[href]").ok(),
    })
}

fn compile_optional(value: &Option<String>) -> LumiResult<Option<Selector>> {
    match value {
        Some(raw) => compile_optional_str(raw),
        None => Ok(None),
    }
}

fn compile_optional_str(raw: &str) -> LumiResult<Option<Selector>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        Ok(None)
    } else {
        Ok(Some(parse_selector(trimmed)?))
    }
}

fn collect_css_items(
    doc: &Html,
    rule: &SiteCaptureRule,
    selectors: &CompiledSelectors,
    state: &mut AcceptState<'_>,
) {
    let Some(item_selector) = &selectors.item else {
        return;
    };
    let mut matched_ids = HashSet::new();
    for element in doc.select(item_selector) {
        if state.output.candidates.len() >= state.limit {
            break;
        }
        let nested = element
            .ancestors()
            .take(MAX_CAPTURE_DOM_DEPTH)
            .any(|ancestor| matched_ids.contains(&ancestor.id()));
        if nested {
            continue;
        }
        matched_ids.insert(element.id());
        let Some(draft) = draft_from_element(element, rule, selectors, state.base) else {
            continue;
        };
        if !accept_draft(draft, state) {
            break;
        }
    }
}

fn accept_draft(draft: DraftItem, state: &mut AcceptState<'_>) -> bool {
    if state.output.candidates.len() >= state.limit {
        return false;
    }
    let Some(document) = finalize_draft(draft, state.base, state.source_id, state.fetched_at_ms)
    else {
        return true;
    };
    if !state.seen_ids.insert(document.id.clone()) {
        return true;
    }
    let size = candidate_bytes(&document);
    if state.accumulated.saturating_add(size) > MAX_CAPTURE_TOTAL_BYTES {
        return false;
    }
    *state.accumulated = state.accumulated.saturating_add(size);
    state.output.preview_items.push(preview_from(&document));
    state.output.candidates.push(document);
    true
}

fn finalize_draft(
    draft: DraftItem,
    base: &Url,
    source_id: &str,
    fetched_at_ms: i64,
) -> Option<CandidateFeedDocument> {
    let cleaned = clean_html_fragment(&draft.raw_html, Some(base));
    let content_html = truncate_bytes(&cleaned.content_html, MAX_CONTENT_HTML_BYTES);
    let plain_text = truncate_bytes(&cleaned.plain_text, MAX_CONTENT_HTML_BYTES);

    let mut title = truncate_chars(&normalize_plain_text(&draft.title), MAX_TITLE_CHARS);
    if title.is_empty() {
        if let Some(summary) = draft.summary.as_deref() {
            let normalized = normalize_plain_text(summary);
            if !normalized.is_empty() {
                title = truncate_chars(&make_excerpt(&normalized, 80), MAX_TITLE_CHARS);
            }
        }
    }
    if title.is_empty() {
        title = make_excerpt(&plain_text, 80);
    }
    if title.is_empty() {
        if draft.canonical_url.is_none() && plain_text.is_empty() && draft.attachments.is_empty() {
            return None;
        }
        title = "Untitled".to_string();
    }
    title = truncate_chars(&title, MAX_TITLE_CHARS);

    let summary = match draft.summary.as_deref() {
        Some(raw) => {
            let normalized = truncate_bytes(&normalize_plain_text(raw), MAX_SUMMARY_BYTES);
            if normalized.is_empty() {
                make_excerpt(&plain_text, 220)
            } else {
                normalized
            }
        }
        None => make_excerpt(&plain_text, 220),
    };
    let author = draft
        .author
        .as_deref()
        .map(normalize_plain_text)
        .map(|value| truncate_chars(&value, MAX_AUTHOR_CHARS))
        .filter(|value| !value.is_empty());
    let parsed_ts = draft
        .published_raw
        .as_deref()
        .and_then(parse_flexible_timestamp_ms);
    let published_at_estimated = parsed_ts.is_none();
    let published_at = parsed_ts.unwrap_or(fetched_at_ms);
    let canonical_url = draft.canonical_url;
    let unique_key = match canonical_url.as_deref() {
        Some(url) => url_without_fragment(url),
        None => capture_v1_key(&title, &summary),
    };
    let id = deterministic_document_id(source_id, &unique_key);
    let thread_parent_id = draft
        .parent_ref
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|parent_ref| deterministic_document_id(source_id, parent_ref));
    let attachments = draft.attachments;
    let feed_content_hash = compute_feed_content_hash_v2(
        &title,
        canonical_url.as_deref(),
        &content_html,
        &plain_text,
        &attachments,
        thread_parent_id.as_deref(),
    );
    Some(CandidateFeedDocument {
        id,
        canonical_url,
        title,
        author,
        summary,
        content_html,
        plain_text,
        published_at,
        published_at_estimated,
        attachments,
        thread_parent_id,
        feed_content_hash,
    })
}

fn preview_from(document: &CandidateFeedDocument) -> PreviewCaptureItem {
    PreviewCaptureItem {
        title: document.title.clone(),
        canonical_url: document.canonical_url.clone(),
        author: document.author.clone(),
        summary: document.summary.clone(),
        published_at: document.published_at,
        attachments: document.attachments.clone(),
        thread_parent_id: document.thread_parent_id.clone(),
    }
}

fn candidate_bytes(document: &CandidateFeedDocument) -> usize {
    let mut total = document.id.len()
        + document.title.len()
        + document.summary.len()
        + document.content_html.len()
        + document.plain_text.len()
        + document.feed_content_hash.len();
    if let Some(url) = &document.canonical_url {
        total = total.saturating_add(url.len());
    }
    if let Some(author) = &document.author {
        total = total.saturating_add(author.len());
    }
    if let Some(parent) = &document.thread_parent_id {
        total = total.saturating_add(parent.len());
    }
    for attachment in &document.attachments {
        total = total.saturating_add(attachment.url.len());
        if let Some(mime) = &attachment.mime_type {
            total = total.saturating_add(mime.len());
        }
        if let Some(title) = &attachment.title {
            total = total.saturating_add(title.len());
        }
        if let Some(thumb) = &attachment.thumbnail_url {
            total = total.saturating_add(thumb.len());
        }
    }
    total
}

fn capture_v1_key(title: &str, summary: &str) -> String {
    let norm_title = normalize_plain_text(title);
    let norm_summary = normalize_plain_text(summary);
    let mut hasher = Sha256::new();
    hasher.update(norm_title.as_bytes());
    hasher.update(b"\0");
    hasher.update(norm_summary.as_bytes());
    format!("capture_v1:{}", hex::encode(hasher.finalize()))
}

fn url_without_fragment(url: &str) -> String {
    if let Ok(mut parsed) = Url::parse(url) {
        parsed.set_fragment(None);
        return parsed.to_string();
    }
    match url.split_once('#') {
        Some((head, _)) => head.to_string(),
        None => url.to_string(),
    }
}

fn draft_from_element(
    item: ElementRef<'_>,
    rule: &SiteCaptureRule,
    selectors: &CompiledSelectors,
    base: &Url,
) -> Option<DraftItem> {
    let title = extract_title(item, rule, selectors);
    let canonical_url = extract_link(item, rule, selectors, base);
    let summary = extract_labeled_text(
        item,
        selectors.summary.as_ref(),
        rule.summary_attr.as_deref(),
    );
    let author = extract_labeled_text(item, selectors.author.as_ref(), rule.author_attr.as_deref())
        .map(|value| truncate_chars(&value, MAX_AUTHOR_CHARS));
    let published_raw = extract_published(item, rule, selectors);
    let parent_ref = extract_parent_ref(item, rule, selectors);
    let raw_html = extract_raw_html(item, selectors.content.as_ref());
    let mut attachments = Vec::new();
    let mut seen_urls = HashSet::new();
    collect_media(
        item,
        selectors.image.as_ref(),
        rule.image_attr.as_deref(),
        base,
        &mut attachments,
        &mut seen_urls,
    );
    collect_media(
        item,
        selectors.media.as_ref(),
        rule.media_attr.as_deref(),
        base,
        &mut attachments,
        &mut seen_urls,
    );
    if title.trim().is_empty()
        && canonical_url.is_none()
        && text_is_blank(summary.as_deref())
        && raw_html.trim().is_empty()
        && attachments.is_empty()
    {
        return None;
    }
    Some(DraftItem {
        title,
        canonical_url,
        author,
        summary,
        raw_html,
        published_raw,
        attachments,
        parent_ref,
    })
}

fn extract_title(
    item: ElementRef<'_>,
    rule: &SiteCaptureRule,
    selectors: &CompiledSelectors,
) -> String {
    let selector = selectors
        .title
        .as_ref()
        .or(selectors.fallback_title.as_ref());
    let Some(selector) = selector else {
        return String::new();
    };
    let Some(element) = first_match(item, selector) else {
        return String::new();
    };
    let text = if selectors.title.is_some() {
        read_text_or_attr(element, rule.title_attr.as_deref())
    } else {
        read_text_or_attr(element, None)
    };
    truncate_chars(&text, MAX_TITLE_CHARS)
}

fn extract_link(
    item: ElementRef<'_>,
    rule: &SiteCaptureRule,
    selectors: &CompiledSelectors,
    base: &Url,
) -> Option<String> {
    let element = if let Some(selector) = selectors.link.as_ref() {
        first_match(item, selector)?
    } else {
        first_match(item, selectors.fallback_link.as_ref()?)?
    };
    let raw = if let Some(attr) = rule.link_attr.as_deref() {
        element.attr(attr.trim())?
    } else {
        element.attr("href")?
    };
    resolve_http_url(raw, base)
}

fn extract_labeled_text(
    item: ElementRef<'_>,
    selector: Option<&Selector>,
    attr: Option<&str>,
) -> Option<String> {
    let element = first_match(item, selector?)?;
    let text = read_text_or_attr(element, attr);
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

fn extract_published(
    item: ElementRef<'_>,
    rule: &SiteCaptureRule,
    selectors: &CompiledSelectors,
) -> Option<String> {
    let element = first_match(item, selectors.published.as_ref()?)?;
    if let Some(attr) = rule.published_attr.as_deref() {
        return nonempty_attr(element, attr.trim());
    }
    if let Some(value) = nonempty_attr(element, "datetime") {
        return Some(value);
    }
    let text = visible_text(element);
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

fn extract_parent_ref(
    item: ElementRef<'_>,
    rule: &SiteCaptureRule,
    selectors: &CompiledSelectors,
) -> Option<String> {
    let element = first_match(item, selectors.thread_parent.as_ref()?)?;
    if let Some(attr) = rule.thread_parent_attr.as_deref() {
        return nonempty_attr(element, attr.trim());
    }
    for attr in PARENT_ATTRS {
        if let Some(value) = nonempty_attr(element, attr) {
            return Some(value);
        }
    }
    let text = visible_text(element);
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

fn extract_raw_html(item: ElementRef<'_>, selector: Option<&Selector>) -> String {
    let Some(selector) = selector else {
        return truncate_bytes(&item.inner_html(), MAX_CONTENT_HTML_BYTES);
    };
    let mut combined = String::new();
    let mut count = 0usize;
    if selector.matches(&item) {
        combined.push_str(&item.inner_html());
        count += 1;
    }
    for element in item.select(selector) {
        if count >= 8 || combined.len() >= MAX_CONTENT_HTML_BYTES {
            break;
        }
        if element.id() == item.id() {
            continue;
        }
        if !combined.is_empty() {
            combined.push('\n');
        }
        combined.push_str(&element.inner_html());
        count += 1;
    }
    truncate_bytes(&combined, MAX_CONTENT_HTML_BYTES)
}

fn first_match<'a>(item: ElementRef<'a>, selector: &Selector) -> Option<ElementRef<'a>> {
    if selector.matches(&item) {
        Some(item)
    } else {
        item.select(selector).next()
    }
}

fn read_text_or_attr(element: ElementRef<'_>, attr: Option<&str>) -> String {
    if let Some(name) = attr {
        return element
            .attr(name.trim())
            .map(normalize_plain_text)
            .unwrap_or_default();
    }
    let text = visible_text(element);
    if !text.is_empty() {
        return text;
    }
    for key in ["alt", "title", "aria-label"] {
        if let Some(value) = element.attr(key) {
            let normalized = normalize_plain_text(value);
            if !normalized.is_empty() {
                return normalized;
            }
        }
    }
    String::new()
}

fn nonempty_attr(element: ElementRef<'_>, name: &str) -> Option<String> {
    element
        .attr(name)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string)
}

fn collect_media(
    item: ElementRef<'_>,
    selector: Option<&Selector>,
    explicit_attr: Option<&str>,
    base: &Url,
    attachments: &mut Vec<MediaAttachment>,
    seen_urls: &mut HashSet<String>,
) {
    let Some(selector) = selector else {
        return;
    };
    if selector.matches(&item) {
        absorb_media_element(item, explicit_attr, base, attachments, seen_urls);
    }
    for element in item.select(selector) {
        if attachments.len() >= MAX_ATTACHMENTS_PER_ITEM {
            break;
        }
        if element.id() == item.id() {
            continue;
        }
        absorb_media_element(element, explicit_attr, base, attachments, seen_urls);
    }
}

fn absorb_media_element(
    element: ElementRef<'_>,
    explicit_attr: Option<&str>,
    base: &Url,
    attachments: &mut Vec<MediaAttachment>,
    seen_urls: &mut HashSet<String>,
) {
    push_element_media(element, explicit_attr, base, attachments, seen_urls);
    if explicit_attr.is_some() {
        return;
    }
    if !matches!(element.value().name(), "audio" | "video" | "picture") {
        return;
    }
    for child in element.child_elements() {
        if attachments.len() >= MAX_ATTACHMENTS_PER_ITEM {
            break;
        }
        if matches!(child.value().name(), "source" | "img") {
            push_element_media(child, None, base, attachments, seen_urls);
        }
    }
}

fn push_element_media(
    element: ElementRef<'_>,
    explicit_attr: Option<&str>,
    base: &Url,
    attachments: &mut Vec<MediaAttachment>,
    seen_urls: &mut HashSet<String>,
) {
    let Some(raw_url) = raw_media_url(element, explicit_attr) else {
        return;
    };
    let mime = element
        .attr("type")
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| truncate_chars(value, 128));
    let title = element
        .attr("alt")
        .or_else(|| element.attr("title"))
        .map(normalize_plain_text)
        .map(|value| truncate_chars(&value, MAX_AUTHOR_CHARS))
        .filter(|value| !value.is_empty());
    let width = dimension_attr(element, "width");
    let height = dimension_attr(element, "height");
    push_attachment(
        attachments,
        seen_urls,
        raw_url,
        MediaMeta {
            mime_type: mime,
            title,
            width,
            height,
        },
        base,
    );
}

fn raw_media_url<'a>(element: ElementRef<'a>, explicit_attr: Option<&str>) -> Option<&'a str> {
    if let Some(attr) = explicit_attr {
        let raw = element.attr(attr.trim())?;
        if attr.eq_ignore_ascii_case("srcset") {
            return first_srcset_url(raw);
        }
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed)
        }
    } else {
        for attr in ["src", "data-src", "href"] {
            if let Some(raw) = element.attr(attr) {
                let trimmed = raw.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed);
                }
            }
        }
        element.attr("srcset").and_then(first_srcset_url)
    }
}

fn first_srcset_url(srcset: &str) -> Option<&str> {
    for candidate in srcset.split(',') {
        let url = candidate.split_whitespace().next().unwrap_or("").trim();
        if !url.is_empty() {
            return Some(url);
        }
    }
    None
}

fn dimension_attr(element: ElementRef<'_>, name: &str) -> Option<u32> {
    element
        .attr(name)
        .and_then(|value| value.trim().trim_end_matches("px").parse::<u32>().ok())
        .filter(|value| *value > 0 && *value <= 16_384)
}

fn push_attachment(
    attachments: &mut Vec<MediaAttachment>,
    seen_urls: &mut HashSet<String>,
    raw_url: &str,
    meta: MediaMeta,
    base: &Url,
) {
    if attachments.len() >= MAX_ATTACHMENTS_PER_ITEM {
        return;
    }
    let Some(url) = sanitize_media_url(raw_url, Some(base)) else {
        return;
    };
    if url.len() > MAX_URL_LEN || !seen_urls.insert(url.clone()) {
        return;
    }
    let mime_type = meta
        .mime_type
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| truncate_chars(value, 128));
    let kind = classify_media_kind(&url, mime_type.as_deref());
    attachments.push(MediaAttachment {
        url,
        mime_type,
        kind,
        title: meta.title,
        duration_secs: None,
        byte_length: None,
        width: meta.width,
        height: meta.height,
        thumbnail_url: None,
    });
}

fn resolve_http_url(raw: &str, base: &Url) -> Option<String> {
    let resolved = sanitize_link_url(raw, Some(base))?;
    if resolved.len() > MAX_URL_LEN {
        return None;
    }
    let parsed = Url::parse(&resolved).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    Some(resolved)
}

fn visible_text(root: ElementRef<'_>) -> String {
    let mut acc = String::new();
    let mut stack: Vec<_> = root.children().collect();
    stack.reverse();
    let mut visited = 0usize;
    while let Some(node) = stack.pop() {
        visited += 1;
        if visited > MAX_TEXT_NODES || acc.len() > MAX_FIELD_TEXT_BYTES {
            break;
        }
        match node.value() {
            Node::Text(text) => {
                if !acc.is_empty() && !acc.ends_with(' ') {
                    acc.push(' ');
                }
                acc.push_str(text.deref());
            }
            Node::Element(element) => {
                if matches!(
                    element.name(),
                    "script" | "style" | "noscript" | "template" | "svg" | "canvas"
                ) {
                    continue;
                }
                let mut kids: Vec<_> = node.children().collect();
                kids.reverse();
                stack.extend(kids);
            }
            _ => {}
        }
    }
    normalize_plain_text(&acc)
}

fn extract_json_ld_items(doc: &Html, base: &Url, limit: usize) -> Vec<DraftItem> {
    let Ok(selector) = Selector::parse("script") else {
        return Vec::new();
    };
    let mut items = Vec::new();
    let mut blocks = 0usize;
    for element in doc.select(&selector) {
        if blocks >= MAX_JSON_LD_BLOCKS || items.len() >= limit {
            break;
        }
        if !is_json_ld_script(element) {
            continue;
        }
        blocks += 1;
        let raw = element.text().collect::<String>();
        if raw.len() > MAX_JSON_LD_BLOCK_BYTES {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        walk_json_ld(&value, base, limit, 0, &mut 0, &mut items);
    }
    items
}

fn is_json_ld_script(element: ElementRef<'_>) -> bool {
    element.value().name() == "script"
        && element.attr("type").is_some_and(|value| {
            value
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .eq_ignore_ascii_case("application/ld+json")
        })
}

fn walk_json_ld(
    value: &Value,
    base: &Url,
    limit: usize,
    depth: usize,
    steps: &mut usize,
    items: &mut Vec<DraftItem>,
) {
    if depth > MAX_JSON_WALK_DEPTH || items.len() >= limit {
        return;
    }
    *steps = steps.saturating_add(1);
    if *steps > MAX_JSON_WALK_STEPS {
        return;
    }
    match value {
        Value::Array(entries) => {
            for entry in entries.iter().take(500) {
                walk_json_ld(entry, base, limit, depth + 1, steps, items);
                if items.len() >= limit || *steps > MAX_JSON_WALK_STEPS {
                    break;
                }
            }
        }
        Value::Object(map) => {
            let types = schema_types(map.get("@type"));
            if types.iter().any(|name| name == "itemlist") {
                if let Some(elements) = map.get("itemListElement") {
                    walk_json_ld(elements, base, limit, depth + 1, steps, items);
                }
            } else if types.iter().any(|name| name == "listitem") {
                if let Some(item) = map.get("item") {
                    walk_json_ld(item, base, limit, depth + 1, steps, items);
                } else if json_object_has_identity(map) {
                    items.push(draft_from_json_object(map, base));
                }
            } else if types.iter().any(|name| is_article_type(name)) {
                items.push(draft_from_json_object(map, base));
            }
            if items.len() >= limit {
                return;
            }
            if let Some(graph) = map.get("@graph") {
                walk_json_ld(graph, base, limit, depth + 1, steps, items);
            }
            if let Some(main) = map.get("mainEntity") {
                walk_json_ld(main, base, limit, depth + 1, steps, items);
            }
        }
        Value::String(_) | Value::Number(_) | Value::Bool(_) | Value::Null => {}
    }
}

fn schema_types(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::String(text)) => vec![schema_type_name(text)],
        Some(Value::Array(entries)) => entries
            .iter()
            .filter_map(|entry| entry.as_str().map(schema_type_name))
            .collect(),
        _ => Vec::new(),
    }
}

fn schema_type_name(raw: &str) -> String {
    let trimmed = raw.trim();
    let after_slash = trimmed.rsplit('/').next().unwrap_or(trimmed);
    let after_hash = after_slash.rsplit('#').next().unwrap_or(after_slash);
    let leaf = after_hash.rsplit(':').next().unwrap_or(after_hash);
    leaf.to_ascii_lowercase()
}

fn is_article_type(name: &str) -> bool {
    matches!(name, "article" | "newsarticle" | "blogposting")
}

fn json_object_has_identity(map: &serde_json::Map<String, Value>) -> bool {
    map.contains_key("url")
        || map.contains_key("headline")
        || map.contains_key("name")
        || map.contains_key("@id")
}

fn draft_from_json_object(map: &serde_json::Map<String, Value>, base: &Url) -> DraftItem {
    let title =
        json_first_string(map, &["headline", "name", "alternativeHeadline"]).unwrap_or_default();
    let canonical_url = map
        .get("url")
        .and_then(|value| json_string_url(value, 0))
        .or_else(|| {
            map.get("mainEntityOfPage")
                .and_then(|value| json_string_url(value, 0))
        })
        .or_else(|| map.get("@id").and_then(|value| json_string_url(value, 0)))
        .and_then(|url| resolve_http_url(&url, base));
    let author = map.get("author").and_then(|value| json_author(value, 0));
    let summary = json_first_string(map, &["description"]);
    let body = json_first_string(map, &["articleBody", "text"]);
    let raw_html = body.or_else(|| summary.clone()).unwrap_or_default();
    let published_raw = json_first_string(
        map,
        &["datePublished", "dateCreated", "uploadDate", "dateModified"],
    );
    let mut attachments = Vec::new();
    let mut seen_urls = HashSet::new();
    if let Some(image) = map.get("image") {
        for url in json_images(image, 0) {
            push_attachment(
                &mut attachments,
                &mut seen_urls,
                &url,
                MediaMeta {
                    mime_type: None,
                    title: None,
                    width: None,
                    height: None,
                },
                base,
            );
        }
    }
    DraftItem {
        title,
        canonical_url,
        author,
        summary,
        raw_html: truncate_bytes(&raw_html, MAX_CONTENT_HTML_BYTES),
        published_raw,
        attachments,
        parent_ref: None,
    }
}

fn json_first_string(map: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(value) = map.get(*key).and_then(Value::as_str) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn json_string_url(value: &Value, depth: usize) -> Option<String> {
    if depth > 4 {
        return None;
    }
    match value {
        Value::String(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        }
        Value::Object(map) => map
            .get("url")
            .or_else(|| map.get("@id"))
            .or_else(|| map.get("contentUrl"))
            .and_then(|inner| json_string_url(inner, depth + 1)),
        Value::Array(items) => items
            .iter()
            .find_map(|item| json_string_url(item, depth + 1)),
        Value::Number(_) | Value::Bool(_) | Value::Null => None,
    }
}

fn json_author(value: &Value, depth: usize) -> Option<String> {
    if depth > 4 {
        return None;
    }
    match value {
        Value::String(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        }
        Value::Object(map) => map
            .get("name")
            .and_then(|name| json_author(name, depth + 1))
            .or_else(|| {
                let given = map.get("givenName").and_then(Value::as_str).unwrap_or("");
                let family = map.get("familyName").and_then(Value::as_str).unwrap_or("");
                let joined = format!("{given} {family}").trim().to_string();
                if joined.is_empty() {
                    None
                } else {
                    Some(joined)
                }
            }),
        Value::Array(items) => {
            let names: Vec<String> = items
                .iter()
                .filter_map(|item| json_author(item, depth + 1))
                .collect();
            if names.is_empty() {
                None
            } else {
                Some(names.join(", "))
            }
        }
        Value::Number(_) | Value::Bool(_) | Value::Null => None,
    }
}

fn json_images(value: &Value, depth: usize) -> Vec<String> {
    if depth > 4 {
        return Vec::new();
    }
    match value {
        Value::String(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                Vec::new()
            } else {
                vec![trimmed.to_string()]
            }
        }
        Value::Array(items) => items
            .iter()
            .flat_map(|item| json_images(item, depth + 1))
            .take(MAX_ATTACHMENTS_PER_ITEM)
            .collect(),
        Value::Object(map) => map
            .get("url")
            .or_else(|| map.get("contentUrl"))
            .and_then(|url| json_string_url(url, depth + 1))
            .into_iter()
            .collect(),
        Value::Number(_) | Value::Bool(_) | Value::Null => Vec::new(),
    }
}

fn score_container(doc: &Html, selector_text: &'static str) -> Option<ContainerScore> {
    let selector = Selector::parse(selector_text).ok()?;
    let mut matched_ids = HashSet::new();
    let mut count = 0usize;
    let mut image_items = 0usize;
    let mut paragraph_items = 0usize;
    let mut social_items = 0usize;
    let mut signals = ItemSignals::default();
    for element in doc.select(&selector) {
        if count >= MAX_HEURISTIC_SCAN {
            break;
        }
        let nested = element
            .ancestors()
            .take(MAX_CAPTURE_DOM_DEPTH)
            .any(|ancestor| matched_ids.contains(&ancestor.id()));
        if nested {
            continue;
        }
        matched_ids.insert(element.id());
        let observed = inspect_item(element);
        if !observed.anchor && !observed.heading && !has_title_class(element) {
            continue;
        }
        count += 1;
        if observed.image {
            image_items += 1;
        }
        if observed.paragraph {
            paragraph_items += 1;
        }
        if observed.social {
            social_items += 1;
        }
        merge_signals(&mut signals, &observed);
    }
    if count == 0 {
        None
    } else {
        Some(ContainerScore {
            selector: selector_text,
            count,
            image_items,
            paragraph_items,
            social_items,
            signals,
        })
    }
}

fn inspect_item(element: ElementRef<'_>) -> ItemSignals {
    let mut signals = ItemSignals::default();
    observe_element(&mut signals, element);
    let mut seen = 0usize;
    for child in element.descendent_elements() {
        if child.id() == element.id() {
            continue;
        }
        seen += 1;
        if seen > 80 {
            break;
        }
        observe_element(&mut signals, child);
    }
    signals
}

fn observe_element(signals: &mut ItemSignals, element: ElementRef<'_>) {
    match element.value().name() {
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => signals.heading = true,
        "a" => {
            if element
                .attr("href")
                .is_some_and(|href| !href.trim().is_empty())
            {
                signals.anchor = true;
            }
        }
        "p" => signals.paragraph = true,
        "time" => {
            signals.time = true;
            if element
                .attr("datetime")
                .is_some_and(|value| !value.trim().is_empty())
            {
                signals.datetime = true;
            }
        }
        "img" | "picture" => {
            if element
                .attr("src")
                .is_some_and(|value| !value.trim().is_empty())
                || element
                    .attr("data-src")
                    .is_some_and(|value| !value.trim().is_empty())
                || element
                    .attr("srcset")
                    .is_some_and(|value| first_srcset_url(value).is_some())
            {
                signals.image = true;
            }
        }
        "video" | "audio" | "source" => signals.media = true,
        _ => {}
    }
    let rel = element.attr("rel").unwrap_or("");
    if rel
        .split_whitespace()
        .any(|token| token.eq_ignore_ascii_case("author"))
        || class_contains(element, &["author", "byline", "u-author"])
    {
        signals.author = true;
    }
    if SOCIAL_ATTRS
        .iter()
        .any(|attr| nonempty_attr(element, attr).is_some())
        || class_contains(element, &["comment", "reply"])
    {
        signals.social = true;
    }
    if PARENT_ATTRS
        .iter()
        .any(|attr| nonempty_attr(element, attr).is_some())
    {
        signals.parent = true;
    }
}

fn class_contains(element: ElementRef<'_>, needles: &[&str]) -> bool {
    let class_attr = element.attr("class").unwrap_or("");
    let id_attr = element.attr("id").unwrap_or("");
    let haystack = format!("{class_attr} {id_attr}").to_ascii_lowercase();
    haystack.split_whitespace().any(|token| {
        needles
            .iter()
            .any(|needle| token.contains(&needle.to_ascii_lowercase()))
    })
}

fn has_title_class(element: ElementRef<'_>) -> bool {
    class_contains(element, &["title", "headline", "entry-title"])
        && !visible_text(element).is_empty()
}

fn merge_signals(into: &mut ItemSignals, from: &ItemSignals) {
    into.anchor |= from.anchor;
    into.heading |= from.heading;
    into.paragraph |= from.paragraph;
    into.author |= from.author;
    into.time |= from.time;
    into.datetime |= from.datetime;
    into.image |= from.image;
    into.media |= from.media;
    into.social |= from.social;
    into.parent |= from.parent;
}

fn infer_view_mode(selector: &str, score: &ContainerScore) -> ViewMode {
    let image_dominant = score.image_items >= 2 && score.image_items * 2 >= score.count;
    let text_heavy = score.paragraph_items * 2 >= score.count;
    if selector == ".gallery-item" || (image_dominant && !text_heavy) {
        ViewMode::Gallery
    } else if score.social_items > 0 {
        ViewMode::Social
    } else {
        ViewMode::Article
    }
}

fn rule_from_signals(list_url: &str, score: &ContainerScore, use_json_ld: bool) -> SiteCaptureRule {
    let signals = &score.signals;
    let mut rule = blank_rule(list_url, score.selector);
    rule.max_items = u32::try_from(score.count.min(MAX_CAPTURE_ITEMS)).unwrap_or(100);
    rule.use_json_ld = use_json_ld;
    if signals.heading {
        rule.title_selector = Some("h1, h2, h3, h4".to_string());
    } else if signals.anchor {
        rule.title_selector = Some("a".to_string());
    }
    if signals.anchor {
        rule.link_selector = Some("a".to_string());
        rule.link_attr = Some("href".to_string());
    }
    if signals.paragraph {
        rule.summary_selector = Some("p".to_string());
    }
    if signals.author {
        rule.author_selector = Some("[rel=\"author\"], .author, .byline, .u-author".to_string());
    }
    if signals.time {
        rule.published_selector = Some("time".to_string());
        if signals.datetime {
            rule.published_attr = Some("datetime".to_string());
        }
    }
    if signals.image {
        rule.image_selector = Some("img".to_string());
    }
    if signals.media {
        rule.media_selector = Some("video, audio, source".to_string());
    }
    if signals.parent {
        rule.thread_parent_selector =
            Some("[data-parent-id], [data-reply-to], [data-parent]".to_string());
    }
    rule
}

fn text_is_blank(value: Option<&str>) -> bool {
    value.map(str::trim).unwrap_or("").is_empty()
}

fn truncate_chars(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        value.to_string()
    } else {
        value.chars().take(max_chars).collect()
    }
}

fn truncate_bytes(value: &str, max_bytes: usize) -> String {
    if value.len() <= max_bytes {
        return value.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    value[..end].to_string()
}

#[cfg(test)]
mod tests {
    use std::fmt::Write;

    use super::*;
    use crate::error::ErrorCode;
    use crate::feed::{compute_feed_content_hash_v2, deterministic_document_id};
    use crate::models::{MediaKind, ViewMode};

    fn file_name(url: &str) -> &str {
        url.split('?')
            .next()
            .unwrap_or(url)
            .rsplit('/')
            .next()
            .unwrap_or(url)
    }

    fn page() -> Url {
        Url::parse("https://example.com/dir/page").unwrap()
    }

    fn basic_rule(selector: &str) -> SiteCaptureRule {
        let mut rule = blank_rule("https://example.com/list", selector);
        rule.title_selector = Some("h2, a".to_string());
        rule.link_selector = Some("a".to_string());
        rule.link_attr = Some("href".to_string());
        rule
    }

    fn assert_aligned(output: &CaptureExecutionOutput) {
        assert_eq!(output.candidates.len(), output.preview_items.len());
        for (document, preview) in output.candidates.iter().zip(&output.preview_items) {
            assert_eq!(document.title, preview.title);
            assert_eq!(document.canonical_url, preview.canonical_url);
            assert_eq!(document.author, preview.author);
            assert_eq!(document.summary, preview.summary);
            assert_eq!(document.published_at, preview.published_at);
            assert_eq!(document.attachments, preview.attachments);
            assert_eq!(document.thread_parent_id, preview.thread_parent_id);
        }
    }

    fn nested_divs(depth: usize) -> String {
        let mut html = String::from("<html><body>");
        for _ in 0..depth {
            html.push_str("<div>");
        }
        html.push_str("<p>leaf</p>");
        for _ in 0..depth {
            html.push_str("</div>");
        }
        html.push_str("</body></html>");
        html
    }

    #[test]
    fn catalog_lists_six_templates_and_match_skips_wildcards() {
        let catalog = list_site_catalog();
        assert!(catalog.len() >= 6);
        let ids: Vec<&str> = catalog.iter().map(|entry| entry.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "hackernews",
                "lobsters",
                "github-trending",
                "arxiv-recent",
                "generic-photo-gallery",
                "generic-forum-thread",
            ]
        );
        for entry in &catalog {
            assert!(
                validate_capture_rule(&entry.default_rule).is_ok(),
                "{}",
                entry.id
            );
        }
        assert_eq!(catalog[0].default_rule.item_selector, "tr.athing");
        assert_eq!(
            catalog[0].default_rule.title_selector.as_deref(),
            Some(".titleline > a")
        );
        assert_eq!(catalog[0].recommended_view_mode, ViewMode::Social);
        assert_eq!(catalog[1].default_rule.item_selector, "li.story");
        assert_eq!(
            catalog[1].default_rule.link_selector.as_deref(),
            Some(".u-url")
        );
        assert_eq!(catalog[2].default_rule.item_selector, "article.Box-row");
        assert_eq!(
            catalog[2].default_rule.title_selector.as_deref(),
            Some("h2 a")
        );
        assert_eq!(catalog[2].recommended_view_mode, ViewMode::Article);
        assert_eq!(
            catalog[3].default_rule.item_selector,
            "dl#articles dt, article"
        );
        assert_eq!(catalog[3].recommended_view_mode, ViewMode::Article);
        assert_eq!(
            catalog[4].default_rule.item_selector,
            "figure, .gallery-item, article"
        );
        assert_eq!(
            catalog[4].default_rule.image_selector.as_deref(),
            Some("img")
        );
        assert_eq!(catalog[4].recommended_view_mode, ViewMode::Gallery);
        assert_eq!(catalog[4].domain_pattern, "*");
        assert_eq!(
            catalog[5].default_rule.item_selector,
            ".comment, .post, [data-comment-id], article"
        );
        assert_eq!(catalog[5].recommended_view_mode, ViewMode::Social);

        let hn = Url::parse("https://news.ycombinator.com/newest").unwrap();
        let matched = match_site_catalog(&hn);
        assert_eq!(matched.len(), 1);
        assert_eq!(matched[0].id, "hackernews");
        assert_eq!(matched[0].default_rule.list_url, hn.to_string());
        assert_eq!(matched[0].default_rule.item_selector, "tr.athing");

        let sub = Url::parse("https://foo.news.ycombinator.com/").unwrap();
        assert_eq!(match_site_catalog(&sub)[0].id, "hackernews");
        let parent = Url::parse("https://ycombinator.com/").unwrap();
        assert!(match_site_catalog(&parent).is_empty());

        let github = Url::parse("https://github.com/trending").unwrap();
        assert_eq!(match_site_catalog(&github)[0].id, "github-trending");
        assert_eq!(
            match_site_catalog(&github)[0].default_rule.list_url,
            github.to_string()
        );
        let www_github = Url::parse("https://www.github.com/").unwrap();
        assert_eq!(match_site_catalog(&www_github)[0].id, "github-trending");
        assert!(match_site_catalog(&Url::parse("https://notgithub.com/").unwrap()).is_empty());

        assert_eq!(
            match_site_catalog(&Url::parse("https://lobste.rs/").unwrap())[0].id,
            "lobsters"
        );
        let arxiv = Url::parse("https://export.arxiv.org/list/cs/recent").unwrap();
        assert_eq!(match_site_catalog(&arxiv)[0].id, "arxiv-recent");
        let photos = Url::parse("https://photos.example.com/a").unwrap();
        assert!(match_site_catalog(&photos).is_empty());
        assert!(
            catalog
                .iter()
                .filter(|entry| entry.domain_pattern == "*")
                .count()
                >= 2
        );
    }

    #[test]
    fn validate_rejects_has_nth_of_complexity_and_bad_fields() {
        let mut rule = basic_rule("article:has(a)");
        let err = validate_capture_rule(&rule).unwrap_err();
        assert_eq!(err.code(), ErrorCode::ValidationFailed);

        rule.item_selector = "section:HAS( img )".to_string();
        assert_eq!(
            validate_capture_rule(&rule).unwrap_err().code(),
            ErrorCode::ValidationFailed
        );

        rule.item_selector = "li:nth-child(2n+1 of .story)".to_string();
        assert_eq!(
            validate_capture_rule(&rule).unwrap_err().code(),
            ErrorCode::ValidationFailed
        );

        rule.item_selector = "li:nth-child(2)".to_string();
        assert!(validate_capture_rule(&rule).is_ok());
        rule.item_selector = "li:nth-of-type(2)".to_string();
        assert!(validate_capture_rule(&rule).is_ok());

        rule.item_selector = "a, b, c, d, e, f, g, h, i".to_string();
        assert_eq!(
            validate_capture_rule(&rule).unwrap_err().code(),
            ErrorCode::ValidationFailed
        );
        rule.item_selector = "a, b, c, d, e, f, g, h".to_string();
        assert!(validate_capture_rule(&rule).is_ok());

        rule.item_selector = "a b c d e f g h i j".to_string();
        assert_eq!(
            validate_capture_rule(&rule).unwrap_err().code(),
            ErrorCode::ValidationFailed
        );
        rule.item_selector = "a > b > c > d > e > f > g > h > i".to_string();
        assert!(validate_capture_rule(&rule).is_ok());

        rule.item_selector = ":not(a):not(b):not(c)".to_string();
        assert_eq!(
            validate_capture_rule(&rule).unwrap_err().code(),
            ErrorCode::ValidationFailed
        );
        rule.item_selector = ":is(a):where(b)".to_string();
        assert!(validate_capture_rule(&rule).is_ok());

        rule.item_selector = "article".to_string();
        rule.title_attr = Some("1href".to_string());
        assert_eq!(
            validate_capture_rule(&rule).unwrap_err().code(),
            ErrorCode::ValidationFailed
        );
        rule.title_attr = Some(String::new());
        assert_eq!(
            validate_capture_rule(&rule).unwrap_err().code(),
            ErrorCode::ValidationFailed
        );
        rule.title_attr = Some("data-src".to_string());
        assert!(validate_capture_rule(&rule).is_ok());
        rule.title_attr = Some(format!("a{}", "b".repeat(64)));
        assert_eq!(
            validate_capture_rule(&rule).unwrap_err().code(),
            ErrorCode::ValidationFailed
        );
        rule.title_attr = None;

        rule.item_selector = "article\u{0000}".to_string();
        assert_eq!(
            validate_capture_rule(&rule).unwrap_err().code(),
            ErrorCode::ValidationFailed
        );

        rule.item_selector = "article".to_string();
        rule.max_items = 0;
        assert_eq!(
            validate_capture_rule(&rule).unwrap_err().code(),
            ErrorCode::ValidationFailed
        );
        rule.max_items = 101;
        assert_eq!(
            validate_capture_rule(&rule).unwrap_err().code(),
            ErrorCode::ValidationFailed
        );
        rule.max_items = 100;
        assert!(validate_capture_rule(&rule).is_ok());

        rule.list_url = "javascript:alert(1)".to_string();
        assert_eq!(
            validate_capture_rule(&rule).unwrap_err().code(),
            ErrorCode::ValidationFailed
        );
        rule.list_url = "https://example.com/list".to_string();
        rule.item_selector.clear();
        assert_eq!(
            validate_capture_rule(&rule).unwrap_err().code(),
            ErrorCode::ValidationFailed
        );
        rule.use_json_ld = true;
        assert!(validate_capture_rule(&rule).is_ok());
    }

    #[test]
    fn rejects_adversarial_deep_and_wide_dom_before_select() {
        let rule = basic_rule("p");
        let shallow = execute_capture_rule(&nested_divs(20), &page(), &rule, "src", 7).unwrap();
        assert_eq!(shallow.candidates.len(), 1);
        assert!(shallow.candidates[0].plain_text.contains("leaf"));

        let err = execute_capture_rule(&nested_divs(150), &page(), &rule, "src", 7).unwrap_err();
        assert_eq!(err.code(), ErrorCode::ParseFailed);
        assert_eq!(err.to_string(), DOM_LIMIT_MESSAGE);
        assert!(synthesize_heuristic_capture_rule(&nested_divs(150), &page()).is_none());

        let mut wide = String::from("<html><body>");
        for _ in 0..55_000 {
            wide.push_str("<i></i>");
        }
        wide.push_str("</body></html>");
        let err = execute_capture_rule(&wide, &page(), &rule, "src", 7).unwrap_err();
        assert_eq!(err.code(), ErrorCode::ParseFailed);
        assert_eq!(err.to_string(), DOM_LIMIT_MESSAGE);
    }

    #[test]
    fn skips_nested_articles_and_strips_fragment_for_id() {
        let html = r#"
            <html><head><title>Ignored</title>
            <meta property="og:title" content="OG Title"></head><body>
              <article id="outer">
                <a href="https://example.com/outer#section">Outer</a>
                <p>Outer body</p>
                <article id="inner"><a href="https://example.com/inner">Inner</a></article>
                <script>alert(1)</script>
              </article>
              <article id="second"><a href="https://example.com/second">Second</a></article>
            </body></html>"#;
        let mut rule = basic_rule("article");
        rule.summary_selector = Some("p".to_string());
        let output = execute_capture_rule(html, &page(), &rule, "src_nest", 42).unwrap();
        assert_aligned(&output);
        assert_eq!(output.page_title.as_deref(), Some("OG Title"));
        assert_eq!(output.candidates.len(), 2);
        assert_eq!(output.candidates[0].title, "Outer");
        assert_eq!(
            output.candidates[0].canonical_url.as_deref(),
            Some("https://example.com/outer#section")
        );
        assert_eq!(
            output.candidates[0].id,
            deterministic_document_id("src_nest", "https://example.com/outer")
        );
        assert_eq!(output.candidates[1].title, "Second");
        assert!(output
            .candidates
            .iter()
            .all(|doc| { doc.canonical_url.as_deref() != Some("https://example.com/inner") }));
        assert!(!output.candidates[0].content_html.contains("<script"));
        assert!(!output.candidates[0].content_html.contains("alert(1)"));
        assert_eq!(
            output.candidates[0].feed_content_hash,
            compute_feed_content_hash_v2(
                &output.candidates[0].title,
                output.candidates[0].canonical_url.as_deref(),
                &output.candidates[0].content_html,
                &output.candidates[0].plain_text,
                &output.candidates[0].attachments,
                output.candidates[0].thread_parent_id.as_deref(),
            )
        );
    }

    #[test]
    fn combines_json_ld_and_css_without_duplicate_ids() {
        let html = r#"
            <html><head>
              <script type="application/ld+json">
              {
                "@context": "https://schema.org",
                "@type": "ItemList",
                "itemListElement": [
                  {
                    "@type": "ListItem",
                    "position": 1,
                    "item": {
                      "@type": "NewsArticle",
                      "headline": "JSON Story",
                      "url": "https://example.com/json-story#top",
                      "author": {"@type": "Person", "name": "Ada"},
                      "datePublished": "2024-05-01T12:00:00Z",
                      "description": "From JSON-LD",
                      "image": "https://cdn.example.com/j.jpg"
                    }
                  },
                  {
                    "@type": "BlogPosting",
                    "headline": "Also JSON",
                    "url": "/also",
                    "datePublished": "2024-05-02"
                  }
                ]
              }
              </script>
              <script type="application/ld+json">{not json</script>
            </head><body>
              <article><a href="https://example.com/json-story#top">JSON Story duplicate</a><p>CSS copy</p></article>
              <article><a href="https://example.com/css-only">CSS Only</a><p>Only in CSS</p></article>
            </body></html>"#;
        let mut rule = basic_rule("article");
        rule.use_json_ld = true;
        rule.max_items = 10;
        let base = Url::parse("https://example.com/dir/page").unwrap();
        let output = execute_capture_rule(html, &base, &rule, "src_json", 9).unwrap();
        assert_aligned(&output);
        assert_eq!(output.candidates.len(), 3);
        let story = &output.candidates[0];
        assert_eq!(story.title, "JSON Story");
        assert_eq!(story.author.as_deref(), Some("Ada"));
        assert!(!story.published_at_estimated);
        assert_eq!(
            story.published_at,
            parse_flexible_timestamp_ms("2024-05-01T12:00:00Z").unwrap()
        );
        assert_eq!(
            story.id,
            deterministic_document_id("src_json", "https://example.com/json-story")
        );
        assert!(story
            .attachments
            .iter()
            .any(|item| { item.url.contains("j.jpg") && item.kind == MediaKind::Image }));
        assert_eq!(output.candidates[1].title, "Also JSON");
        assert_eq!(
            output.candidates[1].canonical_url.as_deref(),
            Some("https://example.com/also")
        );
        assert_eq!(output.candidates[2].title, "CSS Only");
        assert!(output.candidates[2].published_at_estimated);
        assert_eq!(output.candidates[2].published_at, 9);

        rule.use_json_ld = false;
        let css_only = execute_capture_rule(html, &base, &rule, "src_json", 9).unwrap();
        assert_eq!(css_only.candidates.len(), 2);
        assert!(css_only.candidates.iter().all(|doc| doc.author.is_none()));
    }

    #[test]
    fn json_ld_respects_block_count_and_size_and_empty_selector() {
        let mut html = String::from("<html><head>");
        for index in 0..17 {
            write!(
                html,
                "<script type=\"application/ld+json\">{{\"@type\":\"Article\",\"headline\":\"N{index}\",\"url\":\"https://example.com/n{index}\"}}</script>"
            )
            .unwrap();
        }
        html.push_str("</head><body></body></html>");
        let mut rule = blank_rule("https://example.com/list", "");
        rule.use_json_ld = true;
        rule.max_items = 30;
        let output = execute_capture_rule(&html, &page(), &rule, "src", 1).unwrap();
        assert_eq!(output.candidates.len(), 16);
        assert_eq!(output.candidates[0].title, "N0");
        assert!(output.candidates.iter().all(|doc| doc.title != "N16"));

        let mut oversized = String::from(
            r#"<html><head><script type="application/ld+json">{"@type":"Article","headline":"Big","url":"https://example.com/big","articleBody":""#,
        );
        oversized.push_str(&"x".repeat(300_000));
        oversized.push_str(
            r#""}</script><script type="Application/LD+JSON">{"@type":"https://schema.org/BlogPosting","headline":"Small","url":"https://example.com/small"}</script></head><body></body></html>"#,
        );
        let output = execute_capture_rule(&oversized, &page(), &rule, "src", 1).unwrap();
        assert_eq!(output.candidates.len(), 1);
        assert_eq!(output.candidates[0].title, "Small");
    }

    #[test]
    fn resolves_http_base_ignores_other_schemes_and_extracts_media() {
        let html = r#"
            <html><head><base href="https://cdn.example.com/posts/"></head><body>
              <article>
                <h2>Media</h2>
                <a href="hello.html">Media</a>
                <img src="/images/a.jpg" alt="A" width="640" height="480">
                <img data-src="/images/b.png">
                <img srcset="/images/c.webp 1x, /images/d.webp 2x">
                <img src="javascript:alert(1)">
                <video src="/v.mp4" type="video/mp4"></video>
                <audio><source src="/a.mp3" type="audio/mpeg"></audio>
                <a href="/stream.m3u8">HLS</a>
              </article>
            </body></html>"#;
        let mut rule = basic_rule("article");
        rule.image_selector = Some("img".to_string());
        rule.media_selector = Some("video, audio, source, a[href$='.m3u8']".to_string());
        let output = execute_capture_rule(html, &page(), &rule, "src_media", 5).unwrap();
        assert_eq!(output.candidates.len(), 1);
        let doc = &output.candidates[0];
        assert_eq!(
            doc.canonical_url.as_deref(),
            Some("https://cdn.example.com/posts/hello.html")
        );
        let urls: Vec<&str> = doc
            .attachments
            .iter()
            .map(|item| item.url.as_str())
            .collect();
        assert!(urls.iter().any(|url| file_name(url) == "a.jpg"));
        assert!(urls.iter().any(|url| file_name(url) == "b.png"));
        assert!(urls.iter().any(|url| file_name(url) == "c.webp"));
        assert!(urls.iter().all(|url| file_name(url) != "d.webp"));
        assert!(urls.iter().all(|url| !url.starts_with("javascript:")));
        assert!(doc
            .attachments
            .iter()
            .any(|item| item.kind == MediaKind::Video && file_name(&item.url) == "v.mp4"));
        assert!(doc
            .attachments
            .iter()
            .any(|item| item.kind == MediaKind::Audio && file_name(&item.url) == "a.mp3"));
        assert!(doc.attachments.iter().any(|item| {
            item.kind == MediaKind::HlsStream && file_name(&item.url) == "stream.m3u8"
        }));
        let image = doc
            .attachments
            .iter()
            .find(|item| file_name(&item.url) == "a.jpg")
            .unwrap();
        assert_eq!(image.width, Some(640));
        assert_eq!(image.height, Some(480));
        assert_eq!(image.title.as_deref(), Some("A"));
        let hash_without_media = compute_feed_content_hash_v2(
            &doc.title,
            doc.canonical_url.as_deref(),
            &doc.content_html,
            &doc.plain_text,
            &[],
            None,
        );
        assert_ne!(doc.feed_content_hash, hash_without_media);

        let ftp = r#"<html><head><base href="ftp://files.example/x/"></head><body>
            <article><a href="post.html">Post</a></article></body></html>"#;
        let output = execute_capture_rule(ftp, &page(), &basic_rule("article"), "src", 1).unwrap();
        assert_eq!(
            output.candidates[0].canonical_url.as_deref(),
            Some("https://example.com/dir/post.html")
        );

        let script_base = r#"<html><head><base href="javascript:alert(1)"></head><body>
            <article><a href="rel.html">Rel</a></article></body></html>"#;
        let output =
            execute_capture_rule(script_base, &page(), &basic_rule("article"), "src", 1).unwrap();
        assert_eq!(
            output.candidates[0].canonical_url.as_deref(),
            Some("https://example.com/dir/rel.html")
        );
    }

    #[test]
    fn thread_parent_estimated_timestamp_and_capture_v1_fallback() {
        let html = r#"
            <div class="comment" data-comment-id="c1"><a href="https://example.com/c1">Root</a></div>
            <div class="comment" data-comment-id="c2" data-parent-id=" c1 ">
              <a href="https://example.com/c2">Child</a>
              <time datetime="2024-01-15T00:00:00Z">Jan 15</time>
            </div>
            <article><h2>No Link Title</h2><p>Summary body</p></article>"#;
        let mut rule = basic_rule(".comment");
        rule.thread_parent_selector = Some("[data-parent-id]".to_string());
        rule.thread_parent_attr = Some("data-parent-id".to_string());
        rule.published_selector = Some("time".to_string());
        rule.published_attr = Some("datetime".to_string());
        let output = execute_capture_rule(html, &page(), &rule, "src_thr", 99).unwrap();
        assert_eq!(output.candidates.len(), 2);
        assert!(output.candidates[0].thread_parent_id.is_none());
        assert!(output.candidates[0].published_at_estimated);
        assert_eq!(output.candidates[0].published_at, 99);
        assert_eq!(
            output.candidates[1].thread_parent_id.as_deref(),
            Some(deterministic_document_id("src_thr", "c1").as_str())
        );
        assert!(!output.candidates[1].published_at_estimated);
        assert_eq!(
            output.candidates[1].published_at,
            parse_flexible_timestamp_ms("2024-01-15T00:00:00Z").unwrap()
        );

        let mut bare = basic_rule("article");
        bare.title_selector = Some("h2".to_string());
        bare.summary_selector = Some("p".to_string());
        bare.link_selector = None;
        let output = execute_capture_rule(html, &page(), &bare, "src_fp", 3).unwrap();
        assert_eq!(output.candidates.len(), 1);
        assert!(output.candidates[0].canonical_url.is_none());
        assert_eq!(output.candidates[0].title, "No Link Title");
        assert_eq!(output.candidates[0].summary, "Summary body");
        let key = capture_v1_key("No Link Title", "Summary body");
        assert_eq!(
            output.candidates[0].id,
            deterministic_document_id("src_fp", &key)
        );
        let again = execute_capture_rule(html, &page(), &bare, "src_fp", 3).unwrap();
        assert_eq!(output.candidates[0].id, again.candidates[0].id);
    }

    #[test]
    fn caps_fields_items_attachments_and_total_bytes() {
        let long_title = "T".repeat(600);
        let long_author = "A".repeat(300);
        let long_summary = "S".repeat(5_000);
        let mut html = format!(
            "<article><a href=\"https://example.com/one\">{long_title}</a><span class=\"author\">{long_author}</span><p>{long_summary}</p>"
        );
        for index in 0..40 {
            write!(html, "<img src=\"/img/{index}.jpg\">").unwrap();
        }
        html.push_str("</article>");
        let mut rule = basic_rule("article");
        rule.title_selector = Some("a".to_string());
        rule.author_selector = Some(".author".to_string());
        rule.summary_selector = Some("p".to_string());
        rule.image_selector = Some("img".to_string());
        let output = execute_capture_rule(&html, &page(), &rule, "src", 1).unwrap();
        let doc = &output.candidates[0];
        assert_eq!(doc.title.chars().count(), MAX_TITLE_CHARS);
        assert_eq!(
            doc.author.as_ref().unwrap().chars().count(),
            MAX_AUTHOR_CHARS
        );
        assert!(doc.summary.len() <= MAX_SUMMARY_BYTES);
        assert_eq!(doc.attachments.len(), MAX_ATTACHMENTS_PER_ITEM);

        let mut many = String::from("<html><body>");
        for index in 0..10 {
            write!(
                many,
                "<article><a href=\"https://example.com/i{index}\">Item {index}</a></article>"
            )
            .unwrap();
        }
        many.push_str("</body></html>");
        rule.max_items = 3;
        rule.image_selector = None;
        let output = execute_capture_rule(&many, &page(), &rule, "src", 1).unwrap();
        assert_eq!(output.candidates.len(), 3);
        assert_eq!(output.preview_items.len(), 3);

        let mut heavy = String::from("<html><body>");
        let blob = "y".repeat(100_000);
        for index in 0..25 {
            write!(
                heavy,
                "<article><a href=\"https://example.com/h{index}\">H{index}</a><p>{blob}</p></article>"
            )
            .unwrap();
        }
        heavy.push_str("</body></html>");
        rule.max_items = 100;
        rule.summary_selector = None;
        let output = execute_capture_rule(&heavy, &page(), &rule, "src", 1).unwrap();
        assert!(output.candidates.len() < 25);
        assert!(!output.candidates.is_empty());
        let mut total = 0usize;
        for doc in &output.candidates {
            assert!(doc.content_html.len() <= MAX_CONTENT_HTML_BYTES);
            assert!(doc.plain_text.len() <= MAX_CONTENT_HTML_BYTES);
            total = total.saturating_add(candidate_bytes(doc));
        }
        assert!(total <= MAX_CAPTURE_TOTAL_BYTES);
    }

    #[test]
    fn heuristic_picks_repeatable_container_and_view_mode() {
        let articles = r#"<html><body><main>
            <article><h2><a href="/1">One</a></h2><p>Alpha</p></article>
            <article><h2><a href="/2">Two</a></h2><p>Beta</p></article>
            <article><h2><a href="/3">Three</a></h2><p>Gamma</p></article>
          </main></body></html>"#;
        let page_url = Url::parse("https://example.com/blog#top").unwrap();
        let (rule, count, mode) = synthesize_heuristic_capture_rule(articles, &page_url).unwrap();
        assert_eq!(rule.item_selector, "article");
        assert_eq!(count, 3);
        assert_eq!(mode, ViewMode::Article);
        assert_eq!(rule.list_url, "https://example.com/blog");
        assert_eq!(rule.max_items, 3);
        assert!(validate_capture_rule(&rule).is_ok());
        let captured = execute_capture_rule(articles, &page_url, &rule, "src", 1).unwrap();
        assert_eq!(captured.candidates.len(), 3);

        let gallery = r#"<html><body>
            <div class="gallery-item"><a href="/g/1"><img src="/1.jpg" alt="One"></a></div>
            <div class="gallery-item"><a href="/g/2"><img src="/2.jpg" alt="Two"></a></div>
            <div class="gallery-item"><a href="/g/3"><img src="/3.jpg" alt="Three"></a></div>
          </body></html>"#;
        let (rule, count, mode) = synthesize_heuristic_capture_rule(gallery, &page()).unwrap();
        assert_eq!(rule.item_selector, ".gallery-item");
        assert_eq!(count, 3);
        assert_eq!(mode, ViewMode::Gallery);
        assert_eq!(rule.image_selector.as_deref(), Some("img"));

        let mixed = r#"<html><body>
            <article><h2><a href="/a">A</a></h2></article>
            <article><h2><a href="/b">B</a></h2></article>
            <div class="gallery-item"><a href="/g/1"><img src="/1.jpg"></a></div>
            <div class="gallery-item"><a href="/g/2"><img src="/2.jpg"></a></div>
            <div class="gallery-item"><a href="/g/3"><img src="/3.jpg"></a></div>
            <div class="gallery-item"><a href="/g/4"><img src="/4.jpg"></a></div>
          </body></html>"#;
        let (rule, count, mode) = synthesize_heuristic_capture_rule(mixed, &page()).unwrap();
        assert_eq!(rule.item_selector, ".gallery-item");
        assert_eq!(count, 4);
        assert_eq!(mode, ViewMode::Gallery);

        let social = r#"<html><body>
            <div class="post" data-comment-id="1"><a href="/c/1">Hello there</a></div>
            <div class="post" data-comment-id="2" data-parent-id="1"><a href="/c/2">Reply text</a></div>
          </body></html>"#;
        let (rule, count, mode) = synthesize_heuristic_capture_rule(social, &page()).unwrap();
        assert_eq!(rule.item_selector, ".post");
        assert_eq!(count, 2);
        assert_eq!(mode, ViewMode::Social);
        assert!(rule.thread_parent_selector.is_some());

        let single =
            r#"<html><body><article><h2><a href="/only">Only</a></h2></article></body></html>"#;
        assert!(synthesize_heuristic_capture_rule(single, &page()).is_none());
    }
}
