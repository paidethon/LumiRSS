//! RSS 2.0 / RSS 1.0 / Atom 1.0 / JSON Feed 1.x normalization.
//!
//! Quick-xml does not expand custom DTD entities. Only the five predefined
//! XML entities are decoded when attribute and text nodes are unescaped.

use std::collections::HashSet;

use chrono::{DateTime, NaiveDate, NaiveDateTime, TimeZone, Utc};
use quick_xml::escape::escape;
use quick_xml::events::{BytesStart, BytesText, Event};
use quick_xml::Reader;
use serde_json::Value;
use sha2::{Digest, Sha256};
use url::Url;

use crate::coordinates::normalize_plain_text;
use crate::db::user::CandidateFeedDocument;
use crate::error::{ErrorCode, LumiError, LumiResult};
use crate::models::{MediaAttachment, MediaKind, SourceKind};
use crate::readability::{clean_html_fragment, make_excerpt, sanitize_link_url};

const MAX_FEED_ENTRIES: usize = 200;
const MAX_XML_CONTAINER_DEPTH: usize = 32;
const MAX_XML_ELEMENT_DEPTH: usize = 256;
const MAX_ATTACHMENTS_PER_ENTRY: usize = 32;

pub fn parse_itunes_duration_secs(raw: &str) -> Option<u32> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(secs) = trimmed.parse::<f64>() {
        if secs.is_finite() && secs >= 0.0 && secs <= (u32::MAX as f64) {
            return Some(secs.round() as u32);
        }
    }
    let parts: Vec<&str> = trimmed.split(':').collect();
    match parts.as_slice() {
        [mm, ss] => {
            let m = mm.trim().parse::<u32>().ok()?;
            let s = ss.trim().split('.').next()?.parse::<u32>().ok()?;
            m.checked_mul(60)?.checked_add(s)
        }
        [hh, mm, ss] => {
            let h = hh.trim().parse::<u32>().ok()?;
            let m = mm.trim().parse::<u32>().ok()?;
            let s = ss.trim().split('.').next()?.parse::<u32>().ok()?;
            h.checked_mul(3600)?
                .checked_add(m.checked_mul(60)?)?
                .checked_add(s)
        }
        _ => None,
    }
}

fn extract_inline_html_images(
    cleaned_html: &str,
    base: Option<&Url>,
    attachments: &mut Vec<MediaAttachment>,
) {
    if cleaned_html.is_empty() || attachments.len() >= MAX_ATTACHMENTS_PER_ENTRY {
        return;
    }
    let Ok(img_sel) = scraper::Selector::parse("img[src]") else {
        return;
    };
    let fragment = scraper::Html::parse_fragment(cleaned_html);
    for img in fragment.select(&img_sel).take(MAX_ATTACHMENTS_PER_ENTRY) {
        if attachments.len() >= MAX_ATTACHMENTS_PER_ENTRY {
            break;
        }
        let Some(raw_src) = img.value().attr("src") else {
            continue;
        };
        let Some(url) = sanitize_media_url(raw_src, base) else {
            continue;
        };
        if attachments.iter().any(|a| a.url == url) {
            continue;
        }
        let title = img
            .value()
            .attr("alt")
            .and_then(polish_label)
            .map(|s| s.chars().take(256).collect());
        let width = img
            .value()
            .attr("width")
            .and_then(|w| w.trim().parse::<u32>().ok())
            .filter(|w| *w > 0 && *w <= 16_384);
        let height = img
            .value()
            .attr("height")
            .and_then(|h| h.trim().parse::<u32>().ok())
            .filter(|h| *h > 0 && *h <= 16_384);
        attachments.push(MediaAttachment {
            url,
            mime_type: None,
            kind: MediaKind::Image,
            title,
            duration_secs: None,
            byte_length: None,
            width,
            height,
            thumbnail_url: None,
        });
    }
}

#[derive(Debug, Clone)]
pub struct ParsedFeed {
    pub kind: SourceKind,
    pub title: Option<String>,
    pub site_url: Option<String>,
    pub entries: Vec<CandidateFeedDocument>,
}

pub fn normalize_feed_url(raw: &str) -> LumiResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(validation_failed("Feed URL is empty"));
    }
    let mut url =
        Url::parse(trimmed).map_err(|_| validation_failed("Feed URL is not a valid URL"))?;
    if url.scheme() != "http" && url.scheme() != "https" {
        return Err(validation_failed("Feed URL must use http or https"));
    }
    if url.host_str().is_none() {
        return Err(validation_failed("Feed URL must include a host"));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(validation_failed(
            "Feed URL must not embed a username or password",
        ));
    }
    url.set_fragment(None);
    Ok(url.to_string())
}

pub fn deterministic_source_id(normalized_feed_url: &str) -> String {
    let hash = sha256_hex(&format!("lumi:source:v1:{normalized_feed_url}"));
    format!("src_{}", &hash[..24])
}

pub fn deterministic_subscription_id(source_id: &str) -> String {
    let hash = sha256_hex(&format!("lumi:sub:v1:{source_id}"));
    format!("sub_{}", &hash[..24])
}

pub fn deterministic_document_id(source_id: &str, unique_key: &str) -> String {
    let hash = sha256_hex(&format!("{source_id}\0{unique_key}"));
    format!("doc_{}", &hash[..24])
}

pub fn compute_feed_content_hash(
    title: &str,
    canonical_url: Option<&str>,
    content_html: &str,
    plain_text: &str,
) -> String {
    compute_feed_content_hash_v2(title, canonical_url, content_html, plain_text, &[], None)
}

/// Backward-compatible v2 content hash: produces the exact v1 SHA-256 digest whenever
/// `attachments` is empty and `thread_parent_id` is `None`, avoiding spurious mass re-ingests
/// while ensuring attachment or threading updates are captured on poll.
pub fn compute_feed_content_hash_v2(
    title: &str,
    canonical_url: Option<&str>,
    content_html: &str,
    plain_text: &str,
    attachments: &[MediaAttachment],
    thread_parent_id: Option<&str>,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(title.as_bytes());
    hasher.update(b"\0");
    hasher.update(canonical_url.unwrap_or("").as_bytes());
    hasher.update(b"\0");
    hasher.update(content_html.as_bytes());
    hasher.update(b"\0");
    hasher.update(plain_text.as_bytes());
    if !attachments.is_empty() {
        if let Ok(att_json) = serde_json::to_string(attachments) {
            hasher.update(b"\0att:");
            hasher.update(att_json.as_bytes());
        }
    }
    if let Some(parent) = thread_parent_id.filter(|s| !s.is_empty()) {
        hasher.update(b"\0thr:");
        hasher.update(parent.as_bytes());
    }
    hex::encode(hasher.finalize())
}

pub fn sanitize_media_url(raw: &str, base: Option<&Url>) -> Option<String> {
    let resolved = sanitize_link_url(raw, base)?;
    let parsed = Url::parse(&resolved).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    if resolved.len() > 2048 {
        return None;
    }
    Some(resolved)
}

pub fn classify_media_kind(url: &str, mime_type: Option<&str>) -> MediaKind {
    let mime = mime_type.unwrap_or("").trim().to_ascii_lowercase();
    let lower_url = url
        .split('?')
        .next()
        .unwrap_or(url)
        .split('#')
        .next()
        .unwrap_or(url)
        .to_ascii_lowercase();

    if mime == "application/vnd.apple.mpegurl"
        || mime == "application/x-mpegurl"
        || lower_url.ends_with(".m3u8")
    {
        return MediaKind::HlsStream;
    }
    if mime.starts_with("audio/")
        || lower_url.ends_with(".mp3")
        || lower_url.ends_with(".m4a")
        || lower_url.ends_with(".aac")
        || lower_url.ends_with(".ogg")
        || lower_url.ends_with(".opus")
        || lower_url.ends_with(".wav")
        || lower_url.ends_with(".flac")
    {
        return MediaKind::Audio;
    }
    if mime.starts_with("video/")
        || lower_url.ends_with(".mp4")
        || lower_url.ends_with(".webm")
        || lower_url.ends_with(".mov")
        || lower_url.ends_with(".m4v")
    {
        return MediaKind::Video;
    }
    if mime.starts_with("image/")
        || lower_url.ends_with(".jpg")
        || lower_url.ends_with(".jpeg")
        || lower_url.ends_with(".png")
        || lower_url.ends_with(".webp")
        || lower_url.ends_with(".gif")
        || lower_url.ends_with(".avif")
    {
        return MediaKind::Image;
    }
    MediaKind::Attachment
}

pub fn parse_flexible_timestamp_ms(raw: &str) -> Option<i64> {
    let value = raw.trim();
    if value.is_empty() {
        return None;
    }
    if let Some(ms) = parse_unix_numeric(value) {
        return Some(ms);
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(value) {
        return Some(dt.timestamp_millis());
    }
    if let Some(ms) = parse_rfc822_family(value) {
        return Some(ms);
    }
    parse_naive_utc(value)
}

pub fn parse_feed(
    raw_bytes: &[u8],
    base_url: Option<&Url>,
    source_id: &str,
    fetched_at_ms: i64,
) -> LumiResult<ParsedFeed> {
    let bytes = strip_bom(raw_bytes);
    if bytes.iter().all(|byte| byte.is_ascii_whitespace()) {
        return Err(parse_failed("Empty feed document"));
    }
    if sniff_json(bytes) {
        parse_json_feed(bytes, base_url, source_id, fetched_at_ms)
    } else {
        parse_xml_feed(bytes, base_url, source_id, fetched_at_ms)
    }
}

fn sha256_hex(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    hex::encode(hasher.finalize())
}

fn parse_failed(message: impl Into<String>) -> LumiError {
    LumiError::new(ErrorCode::ParseFailed, message)
}

fn validation_failed(message: impl Into<String>) -> LumiError {
    LumiError::new(ErrorCode::ValidationFailed, message)
}

fn strip_bom(bytes: &[u8]) -> &[u8] {
    bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes)
}

fn sniff_json(bytes: &[u8]) -> bool {
    bytes
        .iter()
        .find(|byte| !byte.is_ascii_whitespace())
        .copied()
        == Some(b'{')
}

fn parse_unix_numeric(value: &str) -> Option<i64> {
    if !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let number = value.parse::<i64>().ok()?;
    match value.len() {
        10 => Some(number.saturating_mul(1000)),
        13 => Some(number),
        _ => None,
    }
}

fn parse_rfc822_family(value: &str) -> Option<i64> {
    if let Some(ms) = rfc2822_ms(value) {
        return Some(ms);
    }
    let padded = pad_single_digit_day(value);
    if padded != value {
        if let Some(ms) = rfc2822_ms(&padded) {
            return Some(ms);
        }
    }
    let rewritten = rewrite_trailing_tz(&padded)?;
    rfc2822_ms(&rewritten)
}

fn rfc2822_ms(value: &str) -> Option<i64> {
    DateTime::parse_from_rfc2822(value)
        .ok()
        .map(|dt| dt.timestamp_millis())
}

fn rewrite_trailing_tz(value: &str) -> Option<String> {
    let mut parts: Vec<&str> = value.split_whitespace().collect();
    let last = parts.last()?.trim_matches(|ch| ch == ',' || ch == ')');
    let offset = match last.to_ascii_uppercase().as_str() {
        "GMT" | "UTC" | "UT" => "+0000",
        "EST" => "-0500",
        "EDT" => "-0400",
        "CST" => "-0600",
        "CDT" => "-0500",
        "MST" => "-0700",
        "MDT" => "-0600",
        "PST" => "-0800",
        "PDT" => "-0700",
        _ => return None,
    };
    parts.pop();
    let mut rewritten = parts.join(" ");
    rewritten.push(' ');
    rewritten.push_str(offset);
    Some(rewritten)
}

fn pad_single_digit_day(value: &str) -> String {
    let parts: Vec<&str> = value.split_whitespace().collect();
    let mut padded = Vec::with_capacity(parts.len());
    for (index, token) in parts.iter().enumerate() {
        let day = token.trim_end_matches(',');
        let next_is_month = parts
            .get(index + 1)
            .is_some_and(|month| is_month_token(month));
        if next_is_month && day.len() == 1 && day.chars().all(|ch| ch.is_ascii_digit()) {
            padded.push(format!("0{day}"));
        } else {
            padded.push(token.to_string());
        }
    }
    padded.join(" ")
}

fn is_month_token(token: &str) -> bool {
    let head: String = token.chars().take(3).collect();
    matches!(
        head.to_ascii_lowercase().as_str(),
        "jan"
            | "feb"
            | "mar"
            | "apr"
            | "may"
            | "jun"
            | "jul"
            | "aug"
            | "sep"
            | "oct"
            | "nov"
            | "dec"
    )
}

fn parse_naive_utc(value: &str) -> Option<i64> {
    if let Ok(dt) = NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S") {
        return Some(Utc.from_utc_datetime(&dt).timestamp_millis());
    }
    if let Ok(dt) = NaiveDateTime::parse_from_str(value, "%Y-%m-%dT%H:%M:%S") {
        return Some(Utc.from_utc_datetime(&dt).timestamp_millis());
    }
    let date = NaiveDate::parse_from_str(value, "%Y-%m-%d").ok()?;
    let dt = date.and_hms_opt(0, 0, 0)?;
    Some(Utc.from_utc_datetime(&dt).timestamp_millis())
}

fn strip_fragment(url: &str) -> String {
    if let Ok(mut parsed) = Url::parse(url) {
        parsed.set_fragment(None);
        return parsed.to_string();
    }
    match url.split_once('#') {
        Some((head, _)) => head.to_string(),
        None => url.to_string(),
    }
}

fn set_first(slot: &mut Option<String>, value: String) {
    if slot.is_some() {
        return;
    }
    let trimmed = value.trim();
    if !trimmed.is_empty() {
        *slot = Some(trimmed.to_string());
    }
}

fn polish_label(raw: &str) -> Option<String> {
    let normalized = normalize_plain_text(raw);
    if normalized.is_empty() {
        None
    } else {
        Some(normalized)
    }
}

struct RawItem {
    title: Option<String>,
    link: Option<String>,
    link_from_text: bool,
    guid: Option<String>,
    author: Option<String>,
    summary: Option<String>,
    content: Option<String>,
    content_encoded: Option<String>,
    published: Option<String>,
    updated: Option<String>,
    enclosure: Option<String>,
    attachments: Vec<MediaAttachment>,
    itunes_duration_secs: Option<u32>,
    item_thumbnail_url: Option<String>,
    in_reply_to_ref: Option<String>,
    base: Option<Url>,
}

impl RawItem {
    fn new(base: Option<Url>) -> Self {
        Self {
            title: None,
            link: None,
            link_from_text: false,
            guid: None,
            author: None,
            summary: None,
            content: None,
            content_encoded: None,
            published: None,
            updated: None,
            enclosure: None,
            attachments: Vec::new(),
            itunes_duration_secs: None,
            item_thumbnail_url: None,
            in_reply_to_ref: None,
            base,
        }
    }

    fn has_signal(&self) -> bool {
        has_text(self.title.as_deref())
            || self.link.is_some()
            || has_text(self.guid.as_deref())
            || has_text(self.content_encoded.as_deref())
            || has_text(self.content.as_deref())
            || has_text(self.summary.as_deref())
            || !self.attachments.is_empty()
    }

    fn raw_date(&self) -> Option<&str> {
        self.published
            .as_deref()
            .filter(|value| !value.is_empty())
            .or(self.updated.as_deref())
    }
}

fn has_text(value: Option<&str>) -> bool {
    value.is_some_and(|text| !text.trim().is_empty())
}

fn finalize_entry(
    source_id: &str,
    fetched_at_ms: i64,
    doc_base: Option<&Url>,
    item: RawItem,
) -> Option<CandidateFeedDocument> {
    if !item.has_signal() {
        return None;
    }
    let raw_body = item
        .content_encoded
        .clone()
        .or_else(|| item.content.clone())
        .or_else(|| item.summary.clone())
        .unwrap_or_default();
    let independent_summary = if item.content_encoded.is_some() || item.content.is_some() {
        item.summary.clone()
    } else {
        None
    };
    let canonical_url = item.link.clone();
    let clean_base = item
        .base
        .clone()
        .or_else(|| {
            canonical_url
                .as_deref()
                .and_then(|url| Url::parse(&strip_fragment(url)).ok())
        })
        .or_else(|| doc_base.cloned());
    let cleaned = clean_html_fragment(&raw_body, clean_base.as_ref());
    let title = item
        .title
        .as_deref()
        .and_then(polish_label)
        .filter(|value| !value.is_empty())
        .or_else(|| {
            let excerpt = make_excerpt(&cleaned.plain_text, 60);
            if excerpt.is_empty() {
                None
            } else {
                Some(excerpt)
            }
        })
        .unwrap_or_else(|| "Untitled".to_string());
    let summary = if let Some(raw_summary) = independent_summary {
        make_excerpt(&normalize_plain_text(&raw_summary), 220)
    } else {
        cleaned.excerpt.clone()
    };
    let author = item
        .author
        .as_deref()
        .and_then(polish_label)
        .filter(|value| !value.is_empty());
    let raw_date = item.raw_date().and_then(parse_flexible_timestamp_ms);
    let published_at_estimated = raw_date.is_none();
    let published_at = raw_date.unwrap_or(fetched_at_ms);
    let guid = item
        .guid
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let unique_key = if let Some(guid) = guid {
        guid.to_string()
    } else if let Some(url) = canonical_url.as_deref() {
        strip_fragment(url)
    } else {
        let date = item.raw_date().unwrap_or("");
        let third = item.enclosure.as_deref().unwrap_or(summary.as_str());
        format!("fallback:{title}|{date}|{third}")
    };
    let id = deterministic_document_id(source_id, &unique_key);
    let mut attachments = item.attachments;
    for att in &mut attachments {
        if matches!(
            att.kind,
            MediaKind::Audio | MediaKind::Video | MediaKind::HlsStream
        ) {
            if att.duration_secs.is_none() {
                att.duration_secs = item.itunes_duration_secs;
            }
            if att.thumbnail_url.is_none() {
                att.thumbnail_url = item.item_thumbnail_url.clone();
            }
        }
    }
    extract_inline_html_images(&cleaned.content_html, clean_base.as_ref(), &mut attachments);
    if attachments.is_empty() {
        if let Some(thumb) = item.item_thumbnail_url {
            attachments.push(MediaAttachment {
                url: thumb,
                mime_type: None,
                kind: MediaKind::Image,
                title: None,
                duration_secs: None,
                byte_length: None,
                width: None,
                height: None,
                thumbnail_url: None,
            });
        }
    }
    let thread_parent_id = item
        .in_reply_to_ref
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|parent_ref| deterministic_document_id(source_id, parent_ref));
    let feed_content_hash = compute_feed_content_hash_v2(
        &title,
        canonical_url.as_deref(),
        &cleaned.content_html,
        &cleaned.plain_text,
        &attachments,
        thread_parent_id.as_deref(),
    );
    Some(CandidateFeedDocument {
        id,
        canonical_url,
        title,
        author,
        summary,
        content_html: cleaned.content_html,
        plain_text: cleaned.plain_text,
        published_at,
        published_at_estimated,
        attachments,
        thread_parent_id,
        feed_content_hash,
    })
}

fn push_deduped(
    entries: &mut Vec<CandidateFeedDocument>,
    seen: &mut HashSet<String>,
    doc: CandidateFeedDocument,
) {
    if entries.len() >= MAX_FEED_ENTRIES {
        return;
    }
    if seen.insert(doc.id.clone()) {
        entries.push(doc);
    }
}

fn parse_json_feed(
    bytes: &[u8],
    base_url: Option<&Url>,
    source_id: &str,
    fetched_at_ms: i64,
) -> LumiResult<ParsedFeed> {
    let value: Value = serde_json::from_slice(bytes)
        .map_err(|err| parse_failed(format!("Invalid JSON Feed: {err}")))?;
    let Some(obj) = value.as_object() else {
        return Err(parse_failed("JSON Feed must be an object"));
    };
    let version = obj.get("version").and_then(Value::as_str).unwrap_or("");
    let items_value = obj.get("items");
    let items_are_array = items_value.is_some_and(Value::is_array);
    if !items_are_array && !version.contains("jsonfeed.org") {
        return Err(parse_failed("Unrecognized JSON Feed document"));
    }
    let mut entries = Vec::new();
    let mut seen = HashSet::new();
    if let Some(items) = items_value.and_then(Value::as_array) {
        for item in items {
            if entries.len() >= MAX_FEED_ENTRIES {
                break;
            }
            let Some(map) = item.as_object() else {
                continue;
            };
            let raw = json_item_to_raw(map, base_url);
            if let Some(doc) = finalize_entry(source_id, fetched_at_ms, base_url, raw) {
                push_deduped(&mut entries, &mut seen, doc);
            }
        }
    }
    Ok(ParsedFeed {
        kind: SourceKind::JsonFeed,
        title: obj
            .get("title")
            .and_then(Value::as_str)
            .and_then(polish_label),
        site_url: obj
            .get("home_page_url")
            .and_then(Value::as_str)
            .and_then(|url| sanitize_link_url(url, base_url)),
        entries,
    })
}

fn json_item_to_raw(item: &serde_json::Map<String, Value>, base: Option<&Url>) -> RawItem {
    let mut raw = RawItem::new(base.cloned());
    raw.guid = json_string(item.get("id"));
    if let Some(url) =
        json_string(item.get("url")).or_else(|| json_string(item.get("external_url")))
    {
        raw.link = sanitize_link_url(&url, base);
    }
    raw.title = json_string(item.get("title"));
    if let Some(html) = json_string(item.get("content_html")) {
        raw.content = Some(html);
    } else if let Some(text) = json_string(item.get("content_text")) {
        raw.content = Some(text);
    }
    raw.summary = json_string(item.get("summary"));
    raw.published = json_string(item.get("date_published"));
    raw.updated = json_string(item.get("date_modified"));
    raw.author = json_author(item);
    if let Some(att_list) = item.get("attachments").and_then(Value::as_array) {
        for entry in att_list.iter().take(MAX_ATTACHMENTS_PER_ENTRY) {
            let Some(url_raw) = entry.get("url").and_then(json_value_string) else {
                continue;
            };
            if let Some(clean_url) = sanitize_media_url(&url_raw, base) {
                set_first(&mut raw.enclosure, clean_url.clone());
                if !raw.attachments.iter().any(|a| a.url == clean_url) {
                    let mime_type = json_string(entry.get("mime_type"));
                    let kind = classify_media_kind(&clean_url, mime_type.as_deref());
                    let title = json_string(entry.get("title"));
                    let byte_length = entry
                        .get("size_in_bytes")
                        .and_then(Value::as_u64)
                        .map(|n| n.min(9_007_199_254_740_991));
                    let duration_secs = entry
                        .get("duration_in_seconds")
                        .and_then(Value::as_u64)
                        .and_then(|n| u32::try_from(n).ok());
                    raw.attachments.push(MediaAttachment {
                        url: clean_url,
                        mime_type,
                        kind,
                        title,
                        duration_secs,
                        byte_length,
                        width: None,
                        height: None,
                        thumbnail_url: None,
                    });
                }
            }
        }
    }
    for img_key in ["image", "banner_image"] {
        if let Some(img_raw) = json_string(item.get(img_key)) {
            if let Some(clean_img) = sanitize_media_url(&img_raw, base) {
                set_first(&mut raw.item_thumbnail_url, clean_img.clone());
                if raw.attachments.len() < MAX_ATTACHMENTS_PER_ENTRY
                    && !raw.attachments.iter().any(|a| a.url == clean_img)
                {
                    raw.attachments.push(MediaAttachment {
                        url: clean_img,
                        mime_type: None,
                        kind: MediaKind::Image,
                        title: None,
                        duration_secs: None,
                        byte_length: None,
                        width: None,
                        height: None,
                        thumbnail_url: None,
                    });
                }
            }
        }
    }
    if raw.base.is_none() {
        raw.base = raw
            .link
            .as_deref()
            .and_then(|url| Url::parse(&strip_fragment(url)).ok());
    }
    raw
}

fn json_author(item: &serde_json::Map<String, Value>) -> Option<String> {
    if let Some(name) = item
        .get("author")
        .and_then(|value| value.get("name"))
        .and_then(Value::as_str)
    {
        let name = name.trim();
        if !name.is_empty() {
            return Some(name.to_string());
        }
    }
    let name = item
        .get("authors")?
        .as_array()?
        .first()?
        .get("name")?
        .as_str()?
        .trim();
    if name.is_empty() {
        None
    } else {
        Some(name.to_string())
    }
}

fn json_string(value: Option<&Value>) -> Option<String> {
    json_value_string(value?).filter(|text| !text.trim().is_empty())
}

fn json_value_string(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.trim().to_string()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

#[derive(Default)]
struct FeedMeta {
    kind: Option<SourceKind>,
    title: Option<String>,
    site_url: Option<String>,
    site_from_text: bool,
}

struct BaseFrame {
    local: String,
    base: Option<Url>,
}

struct ParseState {
    doc_base: Option<Url>,
    source_id: String,
    fetched_at_ms: i64,
    meta: FeedMeta,
    bases: Vec<BaseFrame>,
    open_items: Vec<RawItem>,
    entries: Vec<CandidateFeedDocument>,
    seen: HashSet<String>,
    root_seen: bool,
    root_closed: bool,
}

impl ParseState {
    fn parent_base(&self) -> Option<Url> {
        self.bases
            .last()
            .and_then(|frame| frame.base.clone())
            .or_else(|| self.doc_base.clone())
    }

    fn finish_item(&mut self, item: RawItem) {
        if self.entries.len() >= MAX_FEED_ENTRIES {
            return;
        }
        if let Some(doc) = finalize_entry(
            &self.source_id,
            self.fetched_at_ms,
            self.doc_base.as_ref(),
            item,
        ) {
            push_deduped(&mut self.entries, &mut self.seen, doc);
        }
    }

    fn ensure_root(&mut self, local: &str) -> LumiResult<()> {
        self.meta.kind = Some(match local {
            "feed" => SourceKind::Atom,
            "rss" | "rdf" => SourceKind::Rss,
            "html" | "head" | "body" => {
                return Err(parse_failed("HTML document is not a feed"));
            }
            _ => return Err(parse_failed(format!("Unrecognized feed format <{local}>"))),
        });
        self.root_seen = true;
        Ok(())
    }

    fn dispatch(
        &mut self,
        reader: &mut Reader<&[u8]>,
        buf: &mut Vec<u8>,
        local: &str,
        attrs: &[(String, String)],
        empty: bool,
    ) -> LumiResult<()> {
        if self.root_closed {
            if !empty {
                skip_element(reader, buf)?;
            }
            return Ok(());
        }
        if !self.root_seen {
            self.ensure_root(local)?;
        }
        if is_structural(local) {
            self.open_container(reader, buf, local, attrs, empty)
        } else if is_shared_leaf(local) || (is_item_leaf(local) && !self.open_items.is_empty()) {
            self.read_leaf(reader, buf, local, attrs, empty)
        } else if empty {
            Ok(())
        } else {
            skip_element(reader, buf)
        }
    }

    fn open_container(
        &mut self,
        reader: &mut Reader<&[u8]>,
        buf: &mut Vec<u8>,
        local: &str,
        attrs: &[(String, String)],
        empty: bool,
    ) -> LumiResult<()> {
        if self.bases.len() >= MAX_XML_CONTAINER_DEPTH {
            return Err(parse_failed(
                "XML feed container nesting depth limit exceeded",
            ));
        }
        let is_item = local == "item" || local == "entry";
        // Forbid nested `<item>` inside `<item>` (or `<entry>` inside `<entry>`) and cap entries
        if is_item && (!self.open_items.is_empty() || self.entries.len() >= MAX_FEED_ENTRIES) {
            if !empty {
                skip_element(reader, buf)?;
            }
            return Ok(());
        }
        let base = chain_base(self.parent_base().as_ref(), attr_value(attrs, "xml:base"));
        if is_item {
            let item = RawItem::new(base.clone());
            if empty {
                self.finish_item(item);
            } else {
                self.bases.push(BaseFrame {
                    local: local.to_string(),
                    base,
                });
                self.open_items.push(item);
            }
            return Ok(());
        }
        if !empty {
            self.bases.push(BaseFrame {
                local: local.to_string(),
                base,
            });
        }
        Ok(())
    }

    fn handle_end(&mut self, local: &str) {
        if local == "item" || local == "entry" {
            if let Some(item) = self.open_items.pop() {
                self.finish_item(item);
            }
        }
        if self.bases.last().is_some_and(|frame| frame.local == local) {
            self.bases.pop();
            if self.bases.is_empty() {
                self.root_closed = true;
            }
        }
    }

    fn read_leaf(
        &mut self,
        reader: &mut Reader<&[u8]>,
        buf: &mut Vec<u8>,
        local: &str,
        attrs: &[(String, String)],
        empty: bool,
    ) -> LumiResult<()> {
        let parent = self.parent_base();
        let base = chain_base(parent.as_ref(), attr_value(attrs, "xml:base"));
        match local {
            "link" => self.read_link(reader, buf, attrs, empty, base.as_ref()),
            "enclosure" => self.read_enclosure(reader, buf, attrs, empty, base.as_ref()),
            "content" => self.read_content(reader, buf, attrs, empty, base.as_ref()),
            "thumbnail" | "image" => self.read_thumbnail(reader, buf, attrs, empty, base.as_ref()),
            "in-reply-to" => self.read_in_reply_to(reader, buf, attrs, empty, base.as_ref()),
            "author" | "contributor" => self.read_author(reader, buf, local, empty),
            _ => self.read_simple(reader, buf, local, empty),
        }
    }

    fn read_link(
        &mut self,
        reader: &mut Reader<&[u8]>,
        buf: &mut Vec<u8>,
        attrs: &[(String, String)],
        empty: bool,
        base: Option<&Url>,
    ) -> LumiResult<()> {
        if let Some(href) = attr_value(attrs, "href") {
            self.note_link(href, attr_value(attrs, "rel"), attrs, false, base);
            if !empty {
                skip_element(reader, buf)?;
            }
            return Ok(());
        }
        if !empty {
            let text = consume_text(reader, buf)?;
            self.note_link(text.trim(), None, attrs, true, base);
        }
        Ok(())
    }

    fn read_enclosure(
        &mut self,
        reader: &mut Reader<&[u8]>,
        buf: &mut Vec<u8>,
        attrs: &[(String, String)],
        empty: bool,
        base: Option<&Url>,
    ) -> LumiResult<()> {
        if let Some(url) = attr_value(attrs, "url").or_else(|| attr_value(attrs, "href")) {
            self.note_media_attachment(url, attrs, base);
        }
        if !empty {
            skip_element(reader, buf)?;
        }
        Ok(())
    }

    fn read_thumbnail(
        &mut self,
        reader: &mut Reader<&[u8]>,
        buf: &mut Vec<u8>,
        attrs: &[(String, String)],
        empty: bool,
        base: Option<&Url>,
    ) -> LumiResult<()> {
        if let Some(raw_url) = attr_value(attrs, "url").or_else(|| attr_value(attrs, "href")) {
            if let Some(clean) = sanitize_media_url(raw_url, base) {
                if let Some(item) = self.open_items.last_mut() {
                    set_first(&mut item.item_thumbnail_url, clean);
                }
            }
        }
        if !empty {
            skip_element(reader, buf)?;
        }
        Ok(())
    }

    fn read_in_reply_to(
        &mut self,
        reader: &mut Reader<&[u8]>,
        buf: &mut Vec<u8>,
        attrs: &[(String, String)],
        empty: bool,
        base: Option<&Url>,
    ) -> LumiResult<()> {
        let parent_ref = attr_value(attrs, "ref")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| attr_value(attrs, "href").and_then(|h| sanitize_link_url(h, base)));
        if let (Some(pref), Some(item)) = (parent_ref, self.open_items.last_mut()) {
            set_first(&mut item.in_reply_to_ref, pref);
        }
        if !empty {
            skip_element(reader, buf)?;
        }
        Ok(())
    }

    fn read_content(
        &mut self,
        reader: &mut Reader<&[u8]>,
        buf: &mut Vec<u8>,
        attrs: &[(String, String)],
        empty: bool,
        base: Option<&Url>,
    ) -> LumiResult<()> {
        let ty = attr_value(attrs, "type").unwrap_or("").to_ascii_lowercase();
        let inline = ty.contains("html") || ty == "text" || ty == "text/plain";
        if let Some(url) = attr_value(attrs, "url") {
            if !inline {
                self.note_media_attachment(url, attrs, base);
                if !empty {
                    skip_element(reader, buf)?;
                }
                return Ok(());
            }
        }
        let body = if empty {
            String::new()
        } else if ty.contains("xhtml") {
            consume_markup(reader, buf)?
        } else {
            consume_text(reader, buf)?
        };
        if let Some(item) = self.open_items.last_mut() {
            set_first(&mut item.content, body);
        }
        Ok(())
    }

    fn read_author(
        &mut self,
        reader: &mut Reader<&[u8]>,
        buf: &mut Vec<u8>,
        local: &str,
        empty: bool,
    ) -> LumiResult<()> {
        if empty {
            return Ok(());
        }
        let Some(name) = capture_author(reader, buf)? else {
            return Ok(());
        };
        let Some(item) = self.open_items.last_mut() else {
            return Ok(());
        };
        if local == "author" {
            item.author = Some(name);
        } else {
            set_first(&mut item.author, name);
        }
        Ok(())
    }

    fn read_simple(
        &mut self,
        reader: &mut Reader<&[u8]>,
        buf: &mut Vec<u8>,
        local: &str,
        empty: bool,
    ) -> LumiResult<()> {
        let text = if empty {
            String::new()
        } else {
            consume_text(reader, buf)?
        };
        self.assign_text(local, text);
        Ok(())
    }

    fn assign_text(&mut self, local: &str, text: String) {
        if text.trim().is_empty() {
            return;
        }
        if let Some(item) = self.open_items.last_mut() {
            match local {
                "title" => set_first(&mut item.title, text),
                "guid" | "id" => set_first(&mut item.guid, text),
                "creator" => set_first(&mut item.author, text),
                "description" | "summary" => set_first(&mut item.summary, text),
                "encoded" => set_first(&mut item.content_encoded, text),
                "pubdate" | "published" | "date" => set_first(&mut item.published, text),
                "updated" | "modified" => set_first(&mut item.updated, text),
                "duration" if item.itunes_duration_secs.is_none() => {
                    item.itunes_duration_secs = parse_itunes_duration_secs(&text);
                }
                _ => {}
            }
            return;
        }
        if local == "title" {
            set_first(&mut self.meta.title, text);
        }
    }

    fn note_link(
        &mut self,
        href: &str,
        rel: Option<&str>,
        attrs: &[(String, String)],
        from_text: bool,
        base: Option<&Url>,
    ) {
        let Some(abs) = sanitize_link_url(href, base) else {
            return;
        };
        match classify_rel(rel, from_text) {
            RelClass::Alternate => {
                if let Some(item) = self.open_items.last_mut() {
                    assign_alternate(&mut item.link, &mut item.link_from_text, abs, from_text);
                } else {
                    assign_alternate(
                        &mut self.meta.site_url,
                        &mut self.meta.site_from_text,
                        abs,
                        from_text,
                    );
                }
            }
            RelClass::Enclosure => self.note_media_attachment(&abs, attrs, base),
            RelClass::ReplyParent => {
                if let Some(item) = self.open_items.last_mut() {
                    let pref = attr_value(attrs, "ref")
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string)
                        .unwrap_or(abs);
                    set_first(&mut item.in_reply_to_ref, pref);
                }
            }
            RelClass::Skip => {}
        }
    }

    fn note_media_attachment(
        &mut self,
        raw_url: &str,
        attrs: &[(String, String)],
        base: Option<&Url>,
    ) {
        let Some(abs) = sanitize_media_url(raw_url, base) else {
            return;
        };
        let Some(item) = self.open_items.last_mut() else {
            return;
        };
        set_first(&mut item.enclosure, abs.clone());
        if item.attachments.len() >= MAX_ATTACHMENTS_PER_ENTRY
            || item.attachments.iter().any(|a| a.url == abs)
        {
            return;
        }
        let mime_type = attr_value(attrs, "type")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(128).collect::<String>());
        let medium = attr_value(attrs, "medium")
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let mut kind = classify_media_kind(&abs, mime_type.as_deref());
        if kind == MediaKind::Attachment {
            kind = match medium.as_str() {
                "image" => MediaKind::Image,
                "audio" => MediaKind::Audio,
                "video" => MediaKind::Video,
                _ => MediaKind::Attachment,
            };
        }
        let title = attr_value(attrs, "title")
            .and_then(polish_label)
            .map(|s| s.chars().take(256).collect());
        let byte_length = attr_value(attrs, "length")
            .or_else(|| attr_value(attrs, "filesize"))
            .and_then(|s| s.trim().parse::<u64>().ok())
            .filter(|n| *n > 0)
            .map(|n| n.min(9_007_199_254_740_991));
        let duration_secs = attr_value(attrs, "duration").and_then(parse_itunes_duration_secs);
        let width = attr_value(attrs, "width")
            .and_then(|s| s.trim().parse::<u32>().ok())
            .filter(|n| *n > 0 && *n <= 16_384);
        let height = attr_value(attrs, "height")
            .and_then(|s| s.trim().parse::<u32>().ok())
            .filter(|n| *n > 0 && *n <= 16_384);

        item.attachments.push(MediaAttachment {
            url: abs,
            mime_type,
            kind,
            title,
            duration_secs,
            byte_length,
            width,
            height,
            thumbnail_url: None,
        });
    }
}

enum RelClass {
    Alternate,
    Enclosure,
    ReplyParent,
    Skip,
}

fn classify_rel(rel: Option<&str>, from_text: bool) -> RelClass {
    if from_text {
        return RelClass::Alternate;
    }
    let value = rel.unwrap_or("alternate").trim().to_ascii_lowercase();
    match value.as_str() {
        "" | "alternate" => RelClass::Alternate,
        "enclosure" => RelClass::Enclosure,
        "in-reply-to" => RelClass::ReplyParent,
        _ => RelClass::Skip,
    }
}

fn assign_alternate(slot: &mut Option<String>, locked: &mut bool, url: String, from_text: bool) {
    if from_text {
        *slot = Some(url);
        *locked = true;
    } else if !*locked && slot.is_none() {
        *slot = Some(url);
    }
}

fn is_structural(local: &str) -> bool {
    matches!(
        local,
        "feed" | "rss" | "rdf" | "channel" | "item" | "entry" | "group"
    )
}

fn is_shared_leaf(local: &str) -> bool {
    matches!(local, "title" | "link")
}

fn is_item_leaf(local: &str) -> bool {
    matches!(
        local,
        "guid"
            | "id"
            | "author"
            | "contributor"
            | "creator"
            | "description"
            | "summary"
            | "encoded"
            | "content"
            | "pubdate"
            | "published"
            | "updated"
            | "modified"
            | "date"
            | "enclosure"
            | "duration"
            | "thumbnail"
            | "image"
            | "in-reply-to"
    )
}

fn chain_base(parent: Option<&Url>, xml_base: Option<&str>) -> Option<Url> {
    let Some(raw) = xml_base.map(str::trim).filter(|value| !value.is_empty()) else {
        return parent.cloned();
    };
    if let Some(parent) = parent {
        if let Ok(joined) = parent.join(raw) {
            return Some(joined);
        }
    }
    Url::parse(raw).ok().or_else(|| parent.cloned())
}

fn parse_xml_feed(
    bytes: &[u8],
    base_url: Option<&Url>,
    source_id: &str,
    fetched_at_ms: i64,
) -> LumiResult<ParsedFeed> {
    let mut reader = Reader::from_reader(bytes);
    reader.config_mut().trim_text(false);
    reader.config_mut().expand_empty_elements = false;
    reader.config_mut().check_end_names = true;
    let mut buf = Vec::new();
    let mut state = ParseState {
        doc_base: base_url.cloned(),
        source_id: source_id.to_string(),
        fetched_at_ms,
        meta: FeedMeta::default(),
        bases: Vec::new(),
        open_items: Vec::new(),
        entries: Vec::new(),
        seen: HashSet::new(),
        root_seen: false,
        root_closed: false,
    };
    loop {
        let mut owned: Option<OwnedTag> = None;
        let mut ended: Option<String> = None;
        match next_event(&mut reader, &mut buf)? {
            Event::Start(element) => {
                owned = Some(owned_tag(&element, false)?);
            }
            Event::Empty(element) => {
                owned = Some(owned_tag(&element, true)?);
            }
            Event::End(element) => {
                ended = Some(qname_local(element.name().as_ref()));
            }
            Event::DocType(text) => {
                let doc_type = String::from_utf8_lossy(text.as_ref()).to_ascii_lowercase();
                if doc_type.contains("html") {
                    return Err(parse_failed("HTML document is not a feed"));
                }
            }
            Event::Eof => {
                if !state.root_seen {
                    return Err(parse_failed("Unrecognized or empty feed"));
                }
                if !state.open_items.is_empty() || !state.bases.is_empty() {
                    return Err(parse_failed("Truncated XML feed"));
                }
                break;
            }
            _ => {}
        }
        if let Some(local) = ended {
            state.handle_end(&local);
        }
        if let Some(tag) = owned {
            state.dispatch(&mut reader, &mut buf, &tag.local, &tag.attrs, tag.empty)?;
        }
    }
    let kind = state
        .meta
        .kind
        .ok_or_else(|| parse_failed("Unrecognized or empty feed"))?;
    Ok(ParsedFeed {
        kind,
        title: state.meta.title.and_then(|title| polish_label(&title)),
        site_url: state.meta.site_url,
        entries: state.entries,
    })
}

struct OwnedTag {
    local: String,
    attrs: Vec<(String, String)>,
    empty: bool,
}

fn owned_tag(element: &BytesStart<'_>, empty: bool) -> LumiResult<OwnedTag> {
    Ok(OwnedTag {
        local: bytes_local(element.local_name().as_ref()),
        attrs: collect_attrs(element)?,
        empty,
    })
}

fn bytes_local(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).to_ascii_lowercase()
}

fn qname_local(name: &[u8]) -> String {
    let start = name
        .iter()
        .position(|byte| *byte == b':')
        .map_or(0, |index| index + 1);
    bytes_local(&name[start..])
}

fn collect_attrs(element: &BytesStart<'_>) -> LumiResult<Vec<(String, String)>> {
    let mut attrs = Vec::new();
    for attr in element.attributes() {
        let attr = attr.map_err(|err| parse_failed(format!("Invalid XML attribute: {err}")))?;
        let key = String::from_utf8_lossy(attr.key.as_ref()).to_ascii_lowercase();
        let value = attr
            .unescape_value()
            .map_err(|err| parse_failed(format!("Invalid XML attribute value: {err}")))?
            .into_owned();
        attrs.push((key, value));
    }
    Ok(attrs)
}

fn attr_value<'a>(attrs: &'a [(String, String)], name: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
}

fn next_event<'a>(reader: &mut Reader<&[u8]>, buf: &'a mut Vec<u8>) -> LumiResult<Event<'a>> {
    buf.clear();
    reader
        .read_event_into(buf)
        .map_err(|err| parse_failed(format!("XML parse error: {err}")))
}

fn skip_element(reader: &mut Reader<&[u8]>, buf: &mut Vec<u8>) -> LumiResult<()> {
    let mut depth = 1usize;
    loop {
        match next_event(reader, buf)? {
            Event::Start(_) => {
                depth += 1;
                if depth > MAX_XML_ELEMENT_DEPTH {
                    return Err(parse_failed("XML element nesting depth limit exceeded"));
                }
            }
            Event::End(_) => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Ok(());
                }
            }
            Event::Eof => return Err(parse_failed("Truncated XML element")),
            _ => {}
        }
    }
}

fn consume_text(reader: &mut Reader<&[u8]>, buf: &mut Vec<u8>) -> LumiResult<String> {
    let mut out = String::new();
    let mut depth = 1usize;
    loop {
        match next_event(reader, buf)? {
            Event::Start(_) => {
                depth += 1;
                if depth > MAX_XML_ELEMENT_DEPTH {
                    return Err(parse_failed(
                        "XML text element nesting depth limit exceeded",
                    ));
                }
            }
            Event::End(_) => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    break;
                }
            }
            Event::Text(text) => push_unescaped(&mut out, &text),
            Event::CData(data) => push_raw_bytes(&mut out, &data),
            Event::Eof => return Err(parse_failed("Truncated XML element")),
            _ => {}
        }
    }
    Ok(out)
}

fn consume_markup(reader: &mut Reader<&[u8]>, buf: &mut Vec<u8>) -> LumiResult<String> {
    let mut out = String::new();
    let mut depth = 1usize;
    loop {
        match next_event(reader, buf)? {
            Event::Start(element) => {
                depth += 1;
                if depth > MAX_XML_ELEMENT_DEPTH {
                    return Err(parse_failed("XML markup nesting depth limit exceeded"));
                }
                push_xml_tag(&mut out, &element, false);
            }
            Event::Empty(element) => push_xml_tag(&mut out, &element, true),
            Event::End(element) => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    break;
                }
                let name = qname_local(element.name().as_ref());
                out.push_str("</");
                out.push_str(&name);
                out.push('>');
            }
            Event::Text(text) => {
                let decoded = match text.unescape() {
                    Ok(value) => value.into_owned(),
                    Err(_) => String::from_utf8_lossy(text.as_ref()).into_owned(),
                };
                out.push_str(&escape(&decoded));
            }
            Event::CData(data) => {
                let raw = String::from_utf8_lossy(&data);
                out.push_str(&escape(raw.as_ref()));
            }
            Event::Eof => return Err(parse_failed("Truncated XML element")),
            _ => {}
        }
    }
    Ok(out)
}

fn push_xml_tag(out: &mut String, element: &BytesStart<'_>, empty: bool) {
    let name = bytes_local(element.local_name().as_ref());
    if name.is_empty() {
        return;
    }
    out.push('<');
    out.push_str(&name);
    for attr in element.attributes().flatten() {
        let key = String::from_utf8_lossy(attr.key.as_ref()).into_owned();
        if key.is_empty() || key == "xmlns" || key.starts_with("xmlns:") {
            continue;
        }
        let Ok(value) = attr.unescape_value() else {
            continue;
        };
        out.push(' ');
        out.push_str(&key);
        out.push_str("=\"");
        out.push_str(&escape(value.as_ref()));
        out.push('"');
    }
    if empty {
        out.push_str("/>");
    } else {
        out.push('>');
    }
}

fn capture_author(reader: &mut Reader<&[u8]>, buf: &mut Vec<u8>) -> LumiResult<Option<String>> {
    let mut name: Option<String> = None;
    let mut loose = String::new();
    let mut depth = 1usize;
    loop {
        let mut read_name = false;
        match next_event(reader, buf)? {
            Event::Start(element) => {
                let local = bytes_local(element.local_name().as_ref());
                if local == "name" && name.is_none() {
                    read_name = true;
                } else {
                    depth += 1;
                }
            }
            Event::Text(text) => {
                if depth == 1 {
                    push_unescaped(&mut loose, &text);
                }
            }
            Event::CData(data) => {
                if depth == 1 {
                    push_raw_bytes(&mut loose, &data);
                }
            }
            Event::End(_) => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    break;
                }
            }
            Event::Eof => return Err(parse_failed("Truncated author element")),
            _ => {}
        }
        if read_name {
            let text = consume_text(reader, buf)?;
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                name = Some(trimmed.to_string());
            }
        }
    }
    if let Some(found) = name {
        return Ok(Some(found));
    }
    let loose = loose.trim();
    if loose.is_empty() {
        Ok(None)
    } else {
        Ok(Some(loose.to_string()))
    }
}

fn push_unescaped(out: &mut String, text: &BytesText<'_>) {
    match text.unescape() {
        Ok(value) => out.push_str(&value),
        Err(_) => push_raw_bytes(out, text.as_ref()),
    }
}

fn push_raw_bytes(out: &mut String, bytes: &[u8]) {
    out.push_str(&String::from_utf8_lossy(bytes));
}

#[cfg(test)]
mod tests {
    use sha2::{Digest, Sha256};
    use url::Url;

    use crate::error::ErrorCode;
    use crate::models::SourceKind;

    use super::*;

    fn ms(raw: &str) -> i64 {
        parse_flexible_timestamp_ms(raw).unwrap()
    }

    #[test]
    fn normalizes_urls_and_stable_ids() {
        assert_eq!(
            normalize_feed_url("HTTPS://Example.COM:443/Path/Feed?a=1&b=2#frag").unwrap(),
            "https://example.com/Path/Feed?a=1&b=2"
        );
        assert_eq!(
            normalize_feed_url("http://Example.com:80/a").unwrap(),
            "http://example.com/a"
        );
        assert!(normalize_feed_url("https://user:pw@example.com/feed").is_err());
        assert!(normalize_feed_url("javascript:alert(1)").is_err());
        assert!(normalize_feed_url("file:///tmp/x").is_err());

        let url = "https://example.com/feed.xml";
        let mut hasher = Sha256::new();
        hasher.update(format!("lumi:source:v1:{url}").as_bytes());
        let source = deterministic_source_id(url);
        assert_eq!(
            source,
            format!("src_{}", &hex::encode(hasher.finalize())[..24])
        );
        assert_eq!(source, deterministic_source_id(url));

        let mut sub_hasher = Sha256::new();
        sub_hasher.update(format!("lumi:sub:v1:{source}").as_bytes());
        assert_eq!(
            deterministic_subscription_id(&source),
            format!("sub_{}", &hex::encode(sub_hasher.finalize())[..24])
        );

        let mut doc_hasher = Sha256::new();
        doc_hasher.update(format!("{source}\0guid-1").as_bytes());
        assert_eq!(
            deterministic_document_id(&source, "guid-1"),
            format!("doc_{}", &hex::encode(doc_hasher.finalize())[..24])
        );
    }

    #[test]
    fn content_hash_matches_null_separated_sha256() {
        let hash = compute_feed_content_hash("Title", Some("https://e/x"), "<p>H</p>", "H");
        let mut hasher = Sha256::new();
        hasher.update(b"Title\0https://e/x\0<p>H</p>\0H");
        assert_eq!(hash, hex::encode(hasher.finalize()));
        assert_eq!(hash.len(), 64);

        let empty_url = compute_feed_content_hash("Title", None, "<p>H</p>", "H");
        let mut hasher = Sha256::new();
        hasher.update(b"Title\0\0<p>H</p>\0H");
        assert_eq!(empty_url, hex::encode(hasher.finalize()));
        assert_ne!(hash, empty_url);
    }

    #[test]
    fn parses_flexible_timestamps() {
        assert_eq!(
            ms("Mon, 15 Jan 2024 12:00:00 EST"),
            ms("2024-01-15T17:00:00Z")
        );
        assert_eq!(
            ms("Mon, 15 Jan 2024 12:00:00 PDT"),
            ms("2024-01-15T19:00:00Z")
        );
        assert_eq!(
            ms("5 Jan 2024 00:00:00 GMT"),
            ms("05 Jan 2024 00:00:00 +0000")
        );
        assert_eq!(ms("2024-01-15 17:00:00"), ms("2024-01-15T17:00:00Z"));
        assert_eq!(ms("2024-01-15T17:00:00"), ms("2024-01-15T17:00:00Z"));
        assert_eq!(ms("2024-01-15"), ms("2024-01-15T00:00:00Z"));
        assert_eq!(ms("1700000000"), 1_700_000_000_000);
        assert_eq!(ms("1700000000000"), 1_700_000_000_000);
        assert!(parse_flexible_timestamp_ms("not a date").is_none());
    }

    #[test]
    fn parses_rss2_encoded_cdata_and_est_timestamp() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
        <rss version="2.0"
             xmlns:content="http://purl.org/rss/1.0/modules/content/"
             xmlns:dc="http://purl.org/dc/elements/1.1/">
          <channel>
            <title>Example RSS</title>
            <link>https://example.com</link>
            <atom:link xmlns:atom="http://www.w3.org/2005/Atom" rel="self" href="https://example.com/rss"/>
            <item>
              <title>Post</title>
              <link>https://example.com/p#section</link>
              <guid isPermaLink="false">guid-1</guid>
              <dc:creator>Ignored</dc:creator>
              <author>Sam</author>
              <pubDate>Mon, 15 Jan 2024 12:00:00 EST</pubDate>
              <description>Summary text</description>
              <content:encoded><![CDATA[<p>Rich body</p>]]></content:encoded>
              <enclosure url="https://example.com/a.mp3" type="audio/mpeg"/>
            </item>
          </channel>
        </rss>"#;
        let parsed = parse_feed(xml.as_bytes(), None, "src_test", 1).unwrap();
        let again = parse_feed(xml.as_bytes(), None, "src_test", 1).unwrap();
        assert_eq!(parsed.kind, SourceKind::Rss);
        assert_eq!(parsed.title.as_deref(), Some("Example RSS"));
        assert_eq!(parsed.site_url.as_deref(), Some("https://example.com/"));
        assert_eq!(parsed.entries.len(), 1);
        let doc = &parsed.entries[0];
        assert_eq!(doc.title, "Post");
        assert_eq!(doc.author.as_deref(), Some("Sam"));
        assert_eq!(doc.summary, "Summary text");
        assert!(doc.plain_text.contains("Rich body"));
        assert_eq!(
            doc.canonical_url.as_deref(),
            Some("https://example.com/p#section")
        );
        assert_eq!(doc.published_at, ms("2024-01-15T17:00:00Z"));
        assert_eq!(doc.id, deterministic_document_id("src_test", "guid-1"));
        assert_eq!(doc.id, again.entries[0].id);
        assert_eq!(doc.feed_content_hash, again.entries[0].feed_content_hash);
        assert_eq!(doc.attachments.len(), 1);
        assert_eq!(doc.attachments[0].kind, MediaKind::Audio);
        assert_eq!(
            doc.feed_content_hash,
            compute_feed_content_hash_v2(
                &doc.title,
                doc.canonical_url.as_deref(),
                &doc.content_html,
                &doc.plain_text,
                &doc.attachments,
                doc.thread_parent_id.as_deref(),
            )
        );
    }

    #[test]
    fn parses_atom_xml_base_xhtml_and_html_content() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
        <feed xmlns="http://www.w3.org/2005/Atom" xml:base="https://example.com/blog/">
          <title>Atom Feed</title>
          <link rel="self" href="https://example.com/blog/atom.xml"/>
          <link href="/"/>
          <entry xml:base="posts/">
            <id>urn:entry:1</id>
            <title>Hello</title>
            <link rel="alternate" href="hello.html"/>
            <author><name>Ada</name><email>ada@example.com</email></author>
            <updated>2024-01-15T12:00:00Z</updated>
            <summary>Short summary</summary>
            <content type="xhtml"><div xmlns="http://www.w3.org/1999/xhtml"><p>Body <b>bold</b></p></div></content>
          </entry>
          <entry>
            <id>urn:entry:2</id>
            <title type="html">Hi &amp; Bye</title>
            <link href="second.html"/>
            <published>2024-02-01T00:00:00Z</published>
            <content type="html">&lt;p&gt;Escaped&lt;/p&gt;</content>
          </entry>
        </feed>"#;
        let base = Url::parse("https://feeds.example/atom.xml").unwrap();
        let parsed = parse_feed(xml.as_bytes(), Some(&base), "src_atom", 5).unwrap();
        assert_eq!(parsed.kind, SourceKind::Atom);
        assert_eq!(parsed.title.as_deref(), Some("Atom Feed"));
        assert_eq!(parsed.site_url.as_deref(), Some("https://example.com/"));
        assert_eq!(parsed.entries.len(), 2);
        assert_eq!(parsed.entries[0].title, "Hello");
        assert_eq!(parsed.entries[0].author.as_deref(), Some("Ada"));
        assert_eq!(
            parsed.entries[0].canonical_url.as_deref(),
            Some("https://example.com/blog/posts/hello.html")
        );
        assert_eq!(parsed.entries[0].summary, "Short summary");
        assert!(parsed.entries[0].plain_text.contains("Body"));
        assert!(parsed.entries[0].plain_text.contains("bold"));
        assert_eq!(parsed.entries[0].published_at, ms("2024-01-15T12:00:00Z"));
        assert_eq!(parsed.entries[1].title, "Hi & Bye");
        assert_eq!(
            parsed.entries[1].canonical_url.as_deref(),
            Some("https://example.com/blog/second.html")
        );
        assert!(parsed.entries[1].plain_text.contains("Escaped"));
    }

    #[test]
    fn parses_rss1_rdf_items_outside_channel() {
        let xml = r#"<?xml version="1.0"?>
        <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"
                 xmlns:dc="http://purl.org/dc/elements/1.1/">
          <channel>
            <title>RDF Feed</title>
            <link>https://example.com/rdf</link>
          </channel>
          <item>
            <title>RDF Item</title>
            <link>https://example.com/rdf/1</link>
            <dc:date>2024-04-01T00:00:00Z</dc:date>
          </item>
        </rdf:RDF>"#;
        let parsed = parse_feed(xml.as_bytes(), None, "src_rdf", 1).unwrap();
        assert_eq!(parsed.kind, SourceKind::Rss);
        assert_eq!(parsed.title.as_deref(), Some("RDF Feed"));
        assert_eq!(parsed.site_url.as_deref(), Some("https://example.com/rdf"));
        assert_eq!(parsed.entries.len(), 1);
        assert_eq!(parsed.entries[0].title, "RDF Item");
        assert_eq!(parsed.entries[0].published_at, ms("2024-04-01T00:00:00Z"));
    }

    #[test]
    fn parses_json_feed_1_1_authors_and_relative_links() {
        let raw = br#"{
            "version": "https://jsonfeed.org/version/1.1",
            "title": "JSON Feed",
            "home_page_url": "/home",
            "items": [{
                "id": "json-1",
                "url": "post/1",
                "title": "Json Title",
                "content_html": "<p>Hello JSON</p>",
                "summary": "Sum",
                "authors": [{"name": "Lin"}],
                "date_published": "2024-03-01T08:00:00Z",
                "attachments": [{"url": "files/a.mp3"}]
            }, {
                "title": "No Id",
                "date_published": "2024-03-02",
                "content_text": "Just text",
                "attachments": [{"url": "https://cdn.example/a.mp3"}]
            }]
        }"#;
        let base = Url::parse("https://news.example/feed.json").unwrap();
        let parsed = parse_feed(raw, Some(&base), "src_json", 9).unwrap();
        assert_eq!(parsed.kind, SourceKind::JsonFeed);
        assert_eq!(parsed.title.as_deref(), Some("JSON Feed"));
        assert_eq!(
            parsed.site_url.as_deref(),
            Some("https://news.example/home")
        );
        assert_eq!(parsed.entries.len(), 2);
        assert_eq!(parsed.entries[0].title, "Json Title");
        assert_eq!(parsed.entries[0].author.as_deref(), Some("Lin"));
        assert_eq!(parsed.entries[0].summary, "Sum");
        assert_eq!(
            parsed.entries[0].canonical_url.as_deref(),
            Some("https://news.example/post/1")
        );
        assert!(parsed.entries[0].plain_text.contains("Hello JSON"));
        assert_eq!(parsed.entries[0].published_at, ms("2024-03-01T08:00:00Z"));
        assert_eq!(
            parsed.entries[0].id,
            deterministic_document_id("src_json", "json-1")
        );
        let fallback = "fallback:No Id|2024-03-02|https://cdn.example/a.mp3";
        assert_eq!(
            parsed.entries[1].id,
            deterministic_document_id("src_json", fallback)
        );
        assert!(parsed.entries[1].plain_text.contains("Just text"));
        assert_eq!(parsed.entries[1].published_at, ms("2024-03-02"));
    }

    #[test]
    fn strips_fragment_for_canonical_unique_key_and_dedups() {
        let xml = r#"<rss><channel>
            <item><title>No Guid</title><link>https://example.com/p#frag</link><description>Body</description></item>
            <item><guid>same</guid><title>First</title></item>
            <item><guid>same</guid><title>Second</title></item>
        </channel></rss>"#;
        let parsed = parse_feed(xml.as_bytes(), None, "src_test", 1).unwrap();
        assert_eq!(parsed.entries.len(), 2);
        assert_eq!(
            parsed.entries[0].canonical_url.as_deref(),
            Some("https://example.com/p#frag")
        );
        assert_eq!(
            parsed.entries[0].id,
            deterministic_document_id("src_test", "https://example.com/p")
        );
        assert_eq!(parsed.entries[1].title, "First");
        assert_eq!(
            parsed.entries[1].id,
            deterministic_document_id("src_test", "same")
        );
    }

    #[test]
    fn fallback_fingerprint_uses_title_date_and_enclosure() {
        let xml = r#"<rss><channel><item>
            <title>Fallback</title>
            <pubDate>Mon, 15 Jan 2024 12:00:00 GMT</pubDate>
            <enclosure url="https://example.com/a.mp3"/>
            <description>Ignored third</description>
        </item></channel></rss>"#;
        let parsed = parse_feed(xml.as_bytes(), None, "src_test", 1).unwrap();
        let key = "fallback:Fallback|Mon, 15 Jan 2024 12:00:00 GMT|https://example.com/a.mp3";
        assert_eq!(
            parsed.entries[0].id,
            deterministic_document_id("src_test", key)
        );
        assert!(parsed.entries[0].canonical_url.is_none());
    }

    #[test]
    fn caps_entries_at_200_and_uses_fetched_at_when_date_missing() {
        let mut xml = String::from("<rss><channel>");
        for index in 0..205 {
            xml.push_str(&format!(
                "<item><title>T{index}</title><guid>{index}</guid></item>"
            ));
        }
        xml.push_str("</channel></rss>");
        let parsed = parse_feed(xml.as_bytes(), None, "src_test", 42).unwrap();
        assert_eq!(parsed.entries.len(), 200);
        assert_eq!(parsed.entries[0].title, "T0");
        assert_eq!(parsed.entries[199].title, "T199");
        assert_eq!(parsed.entries[0].published_at, 42);
    }

    #[test]
    fn rejects_html_and_unknown_payloads() {
        let samples = [
            "<!DOCTYPE html><html><body>nope</body></html>",
            "<html><body></body></html>",
            "<div>not a feed</div>",
            "<<<",
            "",
        ];
        for sample in samples {
            let err = parse_feed(sample.as_bytes(), None, "src", 0).unwrap_err();
            assert_eq!(err.code(), ErrorCode::ParseFailed, "{sample}");
        }
        let err = parse_feed(b"{", None, "src", 0).unwrap_err();
        assert_eq!(err.code(), ErrorCode::ParseFailed);
        let err = parse_feed(br#"{"not":"feed"}"#, None, "src", 0).unwrap_err();
        assert_eq!(err.code(), ErrorCode::ParseFailed);
        let empty = parse_feed(br#"{"items":[]}"#, None, "src", 0).unwrap();
        assert_eq!(empty.kind, SourceKind::JsonFeed);
        assert!(empty.entries.is_empty());
        let bom = b"\xEF\xBB\xBF{\"version\":\"https://jsonfeed.org/version/1\",\"title\":\"Bom\"}";
        let parsed = parse_feed(bom, None, "src", 0).unwrap();
        assert_eq!(parsed.title.as_deref(), Some("Bom"));
    }

    #[test]
    fn rejects_adversarial_deep_nested_xml_containers_and_items() {
        let mut deep_items = String::from("<rss><channel>");
        for _ in 0..500 {
            deep_items.push_str("<item>");
        }
        for _ in 0..500 {
            deep_items.push_str("</item>");
        }
        deep_items.push_str("</channel></rss>");
        let res = parse_feed(deep_items.as_bytes(), None, "src", 0);
        assert!(res.is_err());
    }
}
