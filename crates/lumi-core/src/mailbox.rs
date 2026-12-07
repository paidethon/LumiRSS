//! RFC 822 / MIME `.eml` newsletter parsing and the optional TLS IMAP puller.
//!
//! This module is the single source of truth for turning an untrusted RFC 822 message into a
//! sanitized, coordinate-anchored LumiRSS library chapter:
//!
//! * Hardened pure-Rust MIME walking (`multipart/mixed`, `multipart/alternative`,
//!   `multipart/related`, `message/rfc822`) with explicit Gate 1 M9 bounds (raw size, nesting
//!   depth, part count, decoded part size, inline raster budget).
//! * RFC 2047 encoded-word decoding (`B` / `Q`, UTF-8 and Latin-1 lossless).
//! * Quoted-Printable and Base64 transfer decoding.
//! * Tracking-pixel / remote beacon / relative-subresource stripping plus a strict structural HTML
//!   allow-list (a newsletter body can never smuggle `<script>`, `<svg>`, `on*` handlers or
//!   same-origin cookie requests into the renderer).
//! * Deterministic `DomainCommand` builders that slice one chapter into `""`-join-safe parts so
//!   `rebuild_projections()` round-trips byte-for-byte.
//! * `SecretVault`-backed IMAP configuration that is origin-bound (the password key is derived
//!   from host/port/username) and SSRF-validated before any socket is opened.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use base64::engine::general_purpose::{STANDARD as B64_STANDARD, STANDARD_NO_PAD as B64_NO_PAD};
use base64::Engine as _;
use chrono::DateTime;
use regex::Regex;
use rustls::pki_types::ServerName;
use scraper::{ElementRef, Html, Node};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::blobs::CasBlobStore;
use crate::coordinates::{build_coordinates, chapter_content_sha256, normalize_plain_text};
use crate::db::user::UserStore;
use crate::error::{ErrorCode, LumiError, LumiResult};
use crate::models::{
    ConfigureImapRequest, DocumentCoordinates, DomainCommand, EventActor, ImapMailboxConfig,
    ImapPullResponse, LibraryDocumentMeta, LibraryFormat, TocEntry,
};
use crate::net::{normalize_host_str, AllowlistPolicy, SsrfGuard};
use crate::secrets::SecretVault;

/// Hard raw `.eml` ceiling (Gate 1 M9): 8 MiB.
pub const MAX_EML_BYTES: usize = 8 * 1024 * 1024;
/// Maximum MIME multipart nesting depth (Gate 1 M9).
pub const MAX_MIME_DEPTH: usize = 16;
/// Maximum total number of MIME entities walked per message (Gate 1 M9).
pub const MAX_MIME_PARTS: usize = 64;
/// Maximum decoded size of a single MIME part (Gate 1 M9).
pub const MAX_MIME_PART_BYTES: usize = 8 * 1024 * 1024;
/// Maximum size of one inlined `cid:` raster image.
pub const MAX_INLINE_IMAGE_BYTES: usize = 256 * 1024;
/// Maximum total size of all inlined `cid:` raster images per message.
pub const MAX_INLINE_IMAGES_TOTAL_BYTES: usize = 2 * 1024 * 1024;
/// Hard structural HTML depth bound shared with the article renderer.
pub const MAX_HTML_RENDER_DEPTH: usize = 128;
/// Hard structural HTML node visit bound.
pub const MAX_HTML_NODES: usize = 50_000;
/// Maximum serialized JSON size of one `AttachLibraryChapter` command (Gate 1 H3).
pub const MAX_LIBRARY_EVENT_JSON_BYTES: usize = 192 * 1024;
/// Maximum number of chapter parts accepted by `apply_event`.
pub const MAX_CHAPTER_PARTS: u32 = 1_024;
/// Newsletter summaries are truncated to this many characters.
pub const MAX_SUMMARY_CHARS: usize = 280;
/// Vault key holding the non-secret IMAP configuration JSON.
pub const IMAP_CONFIG_VAULT_KEY: &str = "imap.config";
/// Maximum number of messages returned by a single IMAP pull.
pub const MAX_IMAP_MESSAGES: usize = 32;
/// Maximum accumulated IMAP response bytes for one command (defeats response-flood DoS).
pub const MAX_IMAP_RESPONSE_BYTES: usize = 64 * 1024 * 1024;

const FORBIDDEN_TAGS: &[&str] = &[
    "script", "style", "noscript", "iframe", "frame", "frameset", "object", "embed", "applet",
    "form", "input", "button", "select", "textarea", "option", "optgroup", "datalist", "output",
    "progress", "meter", "template", "svg", "math", "canvas", "meta", "link", "base", "head",
    "title", "video", "audio", "source", "track", "picture", "map", "area", "portal", "dialog",
];

const RASTER_IMAGE_TYPES: &[&str] = &[
    "image/png",
    "image/jpeg",
    "image/gif",
    "image/webp",
    "image/bmp",
];

/// A parsed, sanitized newsletter message ready to become a one-chapter library document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedNewsletterEmail {
    pub message_id: Option<String>,
    pub subject: String,
    pub from_author: Option<String>,
    pub published_at: Option<i64>,
    pub summary: String,
    pub content_html: String,
    pub plain_text: String,
    pub content_sha256: String,
    pub coordinates: DocumentCoordinates,
}

/// Deterministically parses an RFC 822 / MIME `.eml` message into a sanitized newsletter chapter.
///
/// All external subresources (remote tracking pixels, remote stylesheets, relative
/// `../api/v1/...` beacon paths) are stripped; only `cid:` parts explicitly collected from this
/// message as bounded raster images are inlined as `data:` URIs.
pub fn parse_rfc822_eml(raw_bytes: &[u8]) -> LumiResult<ParsedNewsletterEmail> {
    if raw_bytes.len() > MAX_EML_BYTES {
        return Err(LumiError::new(
            ErrorCode::QuotaExceeded,
            format!(
                "RFC822 message exceeds the 8 MiB limit ({} bytes)",
                raw_bytes.len()
            ),
        ));
    }

    let (header_block, body) = split_header_body(raw_bytes);
    let headers = parse_headers(header_block);

    let subject = {
        let decoded = decode_rfc2047(header_value(&headers, "subject").unwrap_or(""));
        let trimmed = decoded.trim();
        if trimmed.is_empty() {
            "(no subject)".to_string()
        } else {
            trimmed.to_string()
        }
    };

    let from_author = header_value(&headers, "from").and_then(parse_from_author);
    let message_id = header_value(&headers, "message-id").and_then(parse_message_id);
    let published_at = header_value(&headers, "date").and_then(parse_rfc822_date);

    let mut scan = MimeScan::default();
    scan_mime_entity(header_block, body, 0, &mut scan)?;

    let chosen_html = scan.html.iter().find_map(|part| {
        let decoded = decode_charset(&part.bytes, part.charset.as_deref());
        if decoded.trim().is_empty() {
            None
        } else {
            Some(decoded)
        }
    });
    let chosen_plain = scan.plain.iter().find_map(|part| {
        let decoded = decode_charset(&part.bytes, part.charset.as_deref());
        if decoded.trim().is_empty() {
            None
        } else {
            Some(decoded)
        }
    });

    let fallback_plain = chosen_plain
        .as_deref()
        .map(normalize_plain_text)
        .unwrap_or_default();
    let mut content_html = String::new();
    let mut plain_text = String::new();
    if let Some(html) = chosen_html {
        let sanitized = sanitize_newsletter_html(&html, &scan.cid_images);
        content_html = sanitized.content_html;
        plain_text = normalize_plain_text(&sanitized.text_blocks.join("\n\n"));
    }
    if plain_text.is_empty() {
        plain_text = fallback_plain;
    }
    if content_html.trim().is_empty() && !plain_text.is_empty() {
        content_html = plain_text_to_paragraphs_html(&plain_text);
    }
    if content_html.trim().is_empty() && plain_text.is_empty() {
        plain_text = normalize_plain_text(&subject);
        content_html = plain_text_to_paragraphs_html(&plain_text);
    }

    let summary = crate::readability::make_excerpt(&plain_text, MAX_SUMMARY_CHARS);
    let content_sha256 = chapter_content_sha256(&plain_text);
    let coordinates = build_coordinates(0, &plain_text);

    Ok(ParsedNewsletterEmail {
        message_id,
        subject,
        from_author,
        published_at,
        summary,
        content_html,
        plain_text,
        content_sha256,
        coordinates,
    })
}

/// Parses `.eml` bytes and immediately builds the deterministic import command batch.
pub fn import_eml_bytes(
    raw_bytes: &[u8],
    options: &NewsletterImportOptions,
) -> LumiResult<(ParsedNewsletterEmail, Vec<DomainCommand>)> {
    let parsed = parse_rfc822_eml(raw_bytes)?;
    let commands = build_newsletter_import_commands(&parsed, options)?;
    Ok((parsed, commands))
}

// ============================ RFC 822 header handling ============================

fn split_header_body(raw: &[u8]) -> (&[u8], &[u8]) {
    if let Some(pos) = find_subslice(raw, b"\r\n\r\n") {
        return (&raw[..pos], &raw[pos + 4..]);
    }
    if let Some(pos) = find_subslice(raw, b"\n\n") {
        return (&raw[..pos], &raw[pos + 2..]);
    }
    if let Some(pos) = find_subslice(raw, b"\r\r") {
        return (&raw[..pos], &raw[pos + 2..]);
    }
    (raw, &[])
}

/// Unfolds RFC 822 headers (`CRLF SP` / `CRLF HTAB` continuations) and lowercases field names.
fn parse_headers(block: &[u8]) -> Vec<(String, String)> {
    let text = decode_lossless_utf8(block);
    let mut entries: Vec<(String, String)> = Vec::new();
    for raw_line in text.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.is_empty() {
            continue;
        }
        if line.starts_with(' ') || line.starts_with('\t') {
            if let Some((_, value)) = entries.last_mut() {
                value.push(' ');
                value.push_str(line.trim());
            }
            continue;
        }
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let normalized = name.trim().to_ascii_lowercase();
        if normalized.is_empty() || normalized.contains(char::is_whitespace) {
            continue;
        }
        entries.push((normalized, value.trim().to_string()));
    }
    entries
}

fn header_value<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
}

fn parse_message_id(raw: &str) -> Option<String> {
    let decoded = decode_rfc2047(raw);
    let trimmed = decoded
        .trim()
        .trim_start_matches('<')
        .trim_end_matches('>')
        .trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn parse_from_author(raw: &str) -> Option<String> {
    let decoded = decode_rfc2047(raw);
    let trimmed = decoded.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(idx) = trimmed.rfind('<') {
        let display = trimmed[..idx].trim().trim_matches('"').trim();
        if !display.is_empty() {
            return Some(display.to_string());
        }
        let address = trimmed[idx..]
            .trim()
            .trim_start_matches('<')
            .trim_end_matches('>')
            .trim();
        if !address.is_empty() {
            return Some(address.to_string());
        }
    }
    Some(trimmed.to_string())
}

fn parse_rfc822_date(raw: &str) -> Option<i64> {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    if let Ok(parsed) = DateTime::parse_from_rfc2822(&collapsed) {
        return Some(parsed.timestamp_millis());
    }
    let without_comment = strip_trailing_comment(&collapsed);
    if let Ok(parsed) = DateTime::parse_from_rfc2822(&without_comment) {
        return Some(parsed.timestamp_millis());
    }
    for pattern in ["%a, %d %b %Y %H:%M:%S %z", "%d %b %Y %H:%M:%S %z"] {
        if let Ok(parsed) = DateTime::parse_from_str(&without_comment, pattern) {
            return Some(parsed.timestamp_millis());
        }
    }
    None
}

fn strip_trailing_comment(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.ends_with(')') {
        if let Some(open) = trimmed.rfind('(') {
            return trimmed[..open].trim().to_string();
        }
    }
    trimmed.to_string()
}

// ============================ Character set decoding ============================

fn decode_lossless_utf8(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_string(),
        Err(_) => decode_latin1(bytes),
    }
}

fn decode_latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|&byte| byte as char).collect()
}

fn decode_charset(bytes: &[u8], charset: Option<&str>) -> String {
    let normalized = charset
        .unwrap_or("utf-8")
        .trim()
        .trim_matches('"')
        .to_ascii_lowercase();
    match normalized.as_str() {
        "utf-8" | "utf8" | "us-ascii" | "ascii" | "ansi_x3.4-1968" => decode_lossless_utf8(bytes),
        _ => decode_latin1(bytes),
    }
}

// ============================ RFC 2047 encoded words ============================

fn encoded_word_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        Regex::new(r"=\?([^?\s]+)\?([BbQq])\?([^?]*)\?=").expect("valid RFC 2047 pattern")
    })
}

/// Decodes RFC 2047 encoded words (`=?UTF-8?B?...?=`, `=?UTF-8?Q?...?=`, case-insensitive) and
/// suppress the linear whitespace that separates two adjacent encoded words.
fn decode_rfc2047(raw: &str) -> String {
    let pattern = encoded_word_pattern();
    let mut decoded = String::with_capacity(raw.len());
    let mut cursor = 0usize;
    let mut previous_was_encoded = false;

    for captures in pattern.captures_iter(raw) {
        let Some(whole) = captures.get(0) else {
            continue;
        };
        let between = &raw[cursor..whole.start()];
        if !(previous_was_encoded && between.chars().all(char::is_whitespace)) {
            decoded.push_str(between);
        }
        let charset = captures.get(1).map(|m| m.as_str()).unwrap_or("utf-8");
        let encoding = captures.get(2).map(|m| m.as_str()).unwrap_or("B");
        let payload = captures.get(3).map(|m| m.as_str()).unwrap_or("");
        let maybe_bytes = if encoding.eq_ignore_ascii_case("B") {
            decode_base64_ignore_whitespace(payload.as_bytes())
        } else {
            Some(decode_q_encoding(payload.as_bytes()))
        };
        match maybe_bytes {
            Some(bytes) => decoded.push_str(&decode_charset(&bytes, Some(charset))),
            None => decoded.push_str(whole.as_str()),
        }
        cursor = whole.end();
        previous_was_encoded = true;
    }
    decoded.push_str(&raw[cursor..]);
    decoded
}

fn decode_q_encoding(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut index = 0usize;
    while index < input.len() {
        match input[index] {
            b'_' => {
                out.push(b' ');
                index += 1;
            }
            b'=' if index + 2 < input.len() => {
                match (hex_value(input[index + 1]), hex_value(input[index + 2])) {
                    (Some(high), Some(low)) => {
                        out.push(high * 16 + low);
                        index += 3;
                    }
                    _ => {
                        out.push(b'=');
                        index += 1;
                    }
                }
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    out
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

// ============================ Transfer encodings ============================

fn decode_quoted_printable(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut index = 0usize;
    while index < input.len() {
        let byte = input[index];
        if byte != b'=' {
            out.push(byte);
            index += 1;
            continue;
        }
        // Soft line break: `=` at end of a CRLF/LF terminated line.
        if input.get(index + 1) == Some(&b'\r') && input.get(index + 2) == Some(&b'\n') {
            index += 3;
            continue;
        }
        if input.get(index + 1) == Some(&b'\n') {
            index += 2;
            continue;
        }
        match (input.get(index + 1), input.get(index + 2)) {
            (Some(&high), Some(&low)) => {
                if let (Some(high), Some(low)) = (hex_value(high), hex_value(low)) {
                    out.push(high * 16 + low);
                    index += 3;
                } else {
                    out.push(byte);
                    index += 1;
                }
            }
            _ => {
                out.push(byte);
                index += 1;
            }
        }
    }
    out
}

fn decode_base64_ignore_whitespace(input: &[u8]) -> Option<Vec<u8>> {
    let filtered: Vec<u8> = input
        .iter()
        .copied()
        .filter(|byte| !byte.is_ascii_whitespace())
        .collect();
    if filtered.is_empty() {
        return Some(Vec::new());
    }
    if let Ok(decoded) = B64_STANDARD.decode(&filtered) {
        return Some(decoded);
    }
    if let Ok(decoded) = B64_NO_PAD.decode(&filtered) {
        return Some(decoded);
    }
    let mut padded = filtered;
    while !padded.len().is_multiple_of(4) {
        padded.push(b'=');
    }
    B64_STANDARD.decode(&padded).ok()
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    if needle.len() > haystack.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

// ============================ MIME walking ============================

#[derive(Debug, Clone, Default)]
struct MimeTextPart {
    bytes: Vec<u8>,
    charset: Option<String>,
}

#[derive(Debug, Default)]
struct MimeScan {
    html: Vec<MimeTextPart>,
    plain: Vec<MimeTextPart>,
    cid_images: HashMap<String, String>,
    parts_seen: usize,
    inline_bytes: usize,
}

fn scan_mime_entity(
    header_block: &[u8],
    body: &[u8],
    depth: usize,
    scan: &mut MimeScan,
) -> LumiResult<()> {
    if depth > MAX_MIME_DEPTH {
        return Err(LumiError::new(
            ErrorCode::ParseFailed,
            format!("MIME multipart nesting depth exceeds {MAX_MIME_DEPTH}"),
        ));
    }
    scan.parts_seen += 1;
    if scan.parts_seen > MAX_MIME_PARTS {
        return Err(LumiError::new(
            ErrorCode::QuotaExceeded,
            format!("MIME message contains more than {MAX_MIME_PARTS} parts"),
        ));
    }

    let headers = parse_headers(header_block);
    let content_type = header_value(&headers, "content-type").unwrap_or("");
    let (kind, params) = parse_mime_content_type(content_type);

    if kind.starts_with("multipart/") {
        let Some(boundary) = params.get("boundary") else {
            return Ok(());
        };
        for raw_part in split_multipart(body, boundary) {
            let (part_headers, part_body) = split_header_body(raw_part);
            scan_mime_entity(part_headers, part_body, depth + 1, scan)?;
        }
        return Ok(());
    }

    if kind == "message/rfc822" {
        let (nested_headers, nested_body) = split_header_body(body);
        return scan_mime_entity(nested_headers, nested_body, depth + 1, scan);
    }

    let transfer_encoding = header_value(&headers, "content-transfer-encoding")
        .unwrap_or("7bit")
        .trim()
        .to_ascii_lowercase();
    let decoded = decode_transfer_encoding(body, &transfer_encoding)?;
    if decoded.len() > MAX_MIME_PART_BYTES {
        return Err(LumiError::new(
            ErrorCode::QuotaExceeded,
            "MIME part exceeds the 8 MiB decoded size limit",
        ));
    }
    let charset = params.get("charset").cloned();

    if kind == "text/html" {
        if !decoded.is_empty() {
            scan.html.push(MimeTextPart {
                bytes: decoded,
                charset,
            });
        }
        return Ok(());
    }
    if kind == "text/plain" {
        if !decoded.is_empty() {
            scan.plain.push(MimeTextPart {
                bytes: decoded,
                charset,
            });
        }
        return Ok(());
    }
    if kind.starts_with("image/") {
        collect_inline_image(&kind, &decoded, &headers, scan);
    }
    Ok(())
}

fn collect_inline_image(
    kind: &str,
    decoded: &[u8],
    headers: &[(String, String)],
    scan: &mut MimeScan,
) {
    if !RASTER_IMAGE_TYPES.contains(&kind) {
        // `image/svg+xml`, `image/x-icon`, `image/tiff`, ... are never inlined.
        return;
    }
    let Some(cid) = header_value(headers, "content-id").and_then(normalize_cid) else {
        return;
    };
    if decoded.is_empty() || decoded.len() > MAX_INLINE_IMAGE_BYTES {
        return;
    }
    if scan.inline_bytes + decoded.len() > MAX_INLINE_IMAGES_TOTAL_BYTES {
        return;
    }
    if scan.cid_images.contains_key(&cid) {
        return;
    }
    if !matches_raster_magic(kind, decoded) {
        return;
    }
    scan.inline_bytes += decoded.len();
    scan.cid_images.insert(
        cid,
        format!("data:{};base64,{}", kind, B64_STANDARD.encode(decoded)),
    );
}

fn normalize_cid(raw: &str) -> Option<String> {
    let trimmed = raw
        .trim()
        .trim_start_matches('<')
        .trim_end_matches('>')
        .trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_ascii_lowercase())
    }
}

fn matches_raster_magic(kind: &str, bytes: &[u8]) -> bool {
    match kind {
        "image/png" => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        "image/jpeg" => bytes.starts_with(b"\xff\xd8\xff"),
        "image/gif" => bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"),
        "image/webp" => bytes.len() >= 12 && bytes.starts_with(b"RIFF") && bytes[8..12].eq(b"WEBP"),
        "image/bmp" => bytes.starts_with(b"BM"),
        _ => false,
    }
}

fn decode_transfer_encoding(body: &[u8], encoding: &str) -> LumiResult<Vec<u8>> {
    match encoding {
        "base64" => decode_base64_ignore_whitespace(body).ok_or_else(|| {
            LumiError::new(
                ErrorCode::ParseFailed,
                "MIME part declares an invalid base64 payload",
            )
        }),
        "quoted-printable" => Ok(decode_quoted_printable(body)),
        // 7bit / 8bit / binary / x-uuencode / unknown: keep raw bytes (charset decoding follows).
        _ => Ok(body.to_vec()),
    }
}

fn split_multipart<'a>(body: &'a [u8], boundary: &str) -> Vec<&'a [u8]> {
    let mut delimiter = Vec::with_capacity(boundary.len() + 2);
    delimiter.extend_from_slice(b"--");
    delimiter.extend_from_slice(boundary.as_bytes());

    let mut marks: Vec<(usize, usize, bool)> = Vec::new();
    let mut search = 0usize;
    while search + delimiter.len() <= body.len() {
        let Some(relative) = find_subslice(&body[search..], &delimiter) else {
            break;
        };
        let pos = search + relative;
        let at_line_start = pos == 0 || body[pos - 1] == b'\n';
        if !at_line_start {
            search = pos + delimiter.len();
            continue;
        }
        let mut cursor = pos + delimiter.len();
        let mut is_closing = false;
        if body[cursor..].starts_with(b"--") {
            is_closing = true;
            cursor += 2;
        }
        let mut line_end = cursor;
        while line_end < body.len() && body[line_end] != b'\n' {
            line_end += 1;
        }
        let segment_start = if line_end < body.len() {
            line_end + 1
        } else {
            body.len()
        };
        marks.push((pos, segment_start, is_closing));
        search = segment_start.max(pos + delimiter.len());
    }

    let mut parts = Vec::new();
    for (index, &(_, segment_start, is_closing)) in marks.iter().enumerate() {
        if is_closing {
            break;
        }
        let end = marks
            .get(index + 1)
            .map(|&(next_pos, _, _)| trim_trailing_line_break(body, segment_start, next_pos))
            .unwrap_or_else(|| trim_trailing_line_break(body, segment_start, body.len()));
        if segment_start <= end {
            parts.push(&body[segment_start..end]);
        }
    }
    parts
}

fn trim_trailing_line_break(body: &[u8], start: usize, end: usize) -> usize {
    let mut out = end;
    if out > start && body[out - 1] == b'\n' {
        out -= 1;
    }
    if out > start && body[out - 1] == b'\r' {
        out -= 1;
    }
    out
}

fn split_mime_params(raw: &str) -> Vec<&str> {
    let mut segments = Vec::new();
    let mut start = 0usize;
    let mut in_quotes = false;
    let mut escaped = false;
    for (index, character) in raw.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match character {
            '\\' if in_quotes => escaped = true,
            '"' => in_quotes = !in_quotes,
            ';' if !in_quotes => {
                segments.push(&raw[start..index]);
                start = index + 1;
            }
            _ => {}
        }
    }
    segments.push(&raw[start..]);
    segments
}

fn parse_mime_content_type(raw: &str) -> (String, HashMap<String, String>) {
    let segments = split_mime_params(raw);
    let mut params = HashMap::new();
    let mut kind = segments
        .first()
        .map(|value| value.trim().to_ascii_lowercase())
        .unwrap_or_default();
    if kind.is_empty() {
        kind = "text/plain".to_string();
    }
    for segment in segments.iter().skip(1) {
        let Some((name, value)) = segment.split_once('=') else {
            continue;
        };
        let name = name.trim().to_ascii_lowercase();
        if name.is_empty() {
            continue;
        }
        let mut value = value.trim().to_string();
        if value.len() >= 2 && value.starts_with('"') && value.ends_with('"') {
            value = value[1..value.len() - 1]
                .replace("\\\\", "\\")
                .replace("\\\"", "\"");
        }
        params.insert(name, value);
    }
    (kind, params)
}

// ============================ Newsletter HTML sanitizer ============================

#[derive(Debug, Clone, Default)]
struct SanitizedNewsletterHtml {
    content_html: String,
    text_blocks: Vec<String>,
}

enum SanitizeOp<'a> {
    Text(&'a str),
    Enter {
        element: ElementRef<'a>,
        depth: usize,
    },
    Exit {
        close_tag: Option<&'static str>,
        is_block: bool,
    },
}

fn sanitize_newsletter_html(
    raw_html: &str,
    cid_images: &HashMap<String, String>,
) -> SanitizedNewsletterHtml {
    let fragment = Html::parse_fragment(raw_html);
    let mut content_html = String::with_capacity(raw_html.len().min(1024 * 1024));
    let mut text_blocks: Vec<String> = Vec::new();
    let mut inline_acc = String::new();

    let mut stack: Vec<SanitizeOp<'_>> = Vec::new();
    push_sanitize_children(&mut stack, fragment.root_element(), 0);
    let mut visited = 0usize;

    while let Some(operation) = stack.pop() {
        visited += 1;
        if visited > MAX_HTML_NODES {
            break;
        }
        match operation {
            SanitizeOp::Text(raw) => {
                content_html.push_str(&escape_html_text(raw));
                inline_acc.push_str(raw);
            }
            SanitizeOp::Exit {
                close_tag,
                is_block,
            } => {
                if let Some(tag) = close_tag {
                    content_html.push_str("</");
                    content_html.push_str(tag);
                    content_html.push('>');
                }
                if is_block {
                    flush_inline_text(&mut inline_acc, &mut text_blocks);
                }
            }
            SanitizeOp::Enter { element, depth } => {
                let value = element.value();
                let tag = value.name();
                if FORBIDDEN_TAGS.contains(&tag) {
                    continue;
                }
                match tag {
                    "br" => {
                        content_html.push_str("<br>");
                        flush_inline_text(&mut inline_acc, &mut text_blocks);
                        continue;
                    }
                    "hr" => {
                        content_html.push_str("<hr>");
                        flush_inline_text(&mut inline_acc, &mut text_blocks);
                        continue;
                    }
                    "img" => {
                        // Only `cid:` parts collected from THIS message are inlined. Every remote
                        // or relative subresource (tracking pixels, `../api/v1/...` beacons) is
                        // dropped before it can reach the renderer.
                        if let Some(src) = value
                            .attr("src")
                            .and_then(|raw| resolve_cid_image(raw, cid_images))
                        {
                            content_html.push_str("<img src=\"");
                            content_html.push_str(&escape_html_attr(&src));
                            content_html.push('"');
                            if let Some(alt) = value
                                .attr("alt")
                                .map(str::trim)
                                .filter(|alt| !alt.is_empty())
                            {
                                content_html.push_str(" alt=\"");
                                content_html.push_str(&escape_html_attr(alt));
                                content_html.push('"');
                            }
                            content_html.push('>');
                        }
                        continue;
                    }
                    _ => {}
                }

                let is_block = is_block_tag(tag);
                if is_block {
                    flush_inline_text(&mut inline_acc, &mut text_blocks);
                }

                let emitted_tag = if depth < MAX_HTML_RENDER_DEPTH {
                    map_newsletter_tag(tag)
                } else {
                    None
                };
                if let Some(out_tag) = emitted_tag {
                    content_html.push('<');
                    content_html.push_str(out_tag);
                    if out_tag == "a" {
                        if let Some(href) = value.attr("href").and_then(sanitize_newsletter_link) {
                            content_html.push_str(" href=\"");
                            content_html.push_str(&escape_html_attr(&href));
                            content_html.push_str("\" rel=\"noopener noreferrer\"");
                        }
                    }
                    if out_tag == "td" || out_tag == "th" {
                        for attribute in ["colspan", "rowspan"] {
                            if let Some(span) = value.attr(attribute).and_then(parse_table_span) {
                                content_html.push(' ');
                                content_html.push_str(attribute);
                                content_html.push_str("=\"");
                                content_html.push_str(&span.to_string());
                                content_html.push('"');
                            }
                        }
                    }
                    content_html.push('>');
                }

                stack.push(SanitizeOp::Exit {
                    close_tag: emitted_tag,
                    is_block,
                });
                push_sanitize_children(&mut stack, element, depth.saturating_add(1));
            }
        }
    }

    flush_inline_text(&mut inline_acc, &mut text_blocks);
    SanitizedNewsletterHtml {
        content_html,
        text_blocks,
    }
}

fn push_sanitize_children<'a>(
    stack: &mut Vec<SanitizeOp<'a>>,
    parent: ElementRef<'a>,
    child_depth: usize,
) {
    let start = stack.len();
    for child in parent.children() {
        match child.value() {
            Node::Text(text) => stack.push(SanitizeOp::Text(text.as_ref())),
            _ => {
                if let Some(element) = ElementRef::wrap(child) {
                    stack.push(SanitizeOp::Enter {
                        element,
                        depth: child_depth,
                    });
                }
            }
        }
    }
    stack[start..].reverse();
}

fn flush_inline_text(inline_acc: &mut String, text_blocks: &mut Vec<String>) {
    let normalized = normalize_plain_text(inline_acc);
    inline_acc.clear();
    for block in normalized.split("\n\n") {
        let trimmed = block.trim();
        if !trimmed.is_empty() {
            text_blocks.push(trimmed.to_string());
        }
    }
}

fn is_block_tag(tag: &str) -> bool {
    matches!(
        tag,
        "p" | "div"
            | "section"
            | "article"
            | "main"
            | "header"
            | "footer"
            | "nav"
            | "aside"
            | "address"
            | "center"
            | "figure"
            | "figcaption"
            | "blockquote"
            | "pre"
            | "ul"
            | "ol"
            | "li"
            | "dl"
            | "dt"
            | "dd"
            | "table"
            | "thead"
            | "tbody"
            | "tfoot"
            | "tr"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
    )
}

fn map_newsletter_tag(tag: &str) -> Option<&'static str> {
    match tag {
        "h1" => Some("h1"),
        "h2" => Some("h2"),
        "h3" => Some("h3"),
        "h4" => Some("h4"),
        "h5" => Some("h5"),
        "h6" => Some("h6"),
        "p" => Some("p"),
        "blockquote" => Some("blockquote"),
        "pre" => Some("pre"),
        "code" | "kbd" | "samp" | "tt" => Some("code"),
        "ul" => Some("ul"),
        "ol" => Some("ol"),
        "li" => Some("li"),
        "a" => Some("a"),
        "strong" | "b" => Some("strong"),
        "em" | "i" | "cite" | "var" => Some("em"),
        "table" => Some("table"),
        "thead" => Some("thead"),
        "tbody" => Some("tbody"),
        "tfoot" => Some("tfoot"),
        "tr" => Some("tr"),
        "td" => Some("td"),
        "th" => Some("th"),
        // Layout containers are flattened into a neutral `div` so table/box based newsletter
        // layouts keep their reading order without importing framework-specific classes.
        "div" | "section" | "article" | "main" | "header" | "footer" | "nav" | "aside"
        | "address" | "center" | "figure" | "figcaption" | "dl" | "dt" | "dd" => Some("div"),
        _ => None,
    }
}

fn resolve_cid_image(raw: &str, cid_images: &HashMap<String, String>) -> Option<String> {
    let trimmed = raw.trim();
    let lowercase = trimmed.to_ascii_lowercase();
    let rest = lowercase.strip_prefix("cid:")?;
    let cid = rest
        .trim()
        .trim_start_matches('<')
        .trim_end_matches('>')
        .trim();
    if cid.is_empty() {
        return None;
    }
    cid_images.get(cid).cloned()
}

fn sanitize_newsletter_link(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return None;
    }
    let lowercase = trimmed.to_ascii_lowercase();
    for scheme in ["http://", "https://", "mailto:"] {
        if lowercase.starts_with(scheme) && trimmed.len() > scheme.len() {
            return Some(trimmed.to_string());
        }
    }
    None
}

fn parse_table_span(raw: &str) -> Option<u32> {
    let trimmed = raw.trim();
    let value: u32 = trimmed.parse().ok()?;
    if (1..=64).contains(&value) {
        Some(value)
    } else {
        None
    }
}

fn plain_text_to_paragraphs_html(plain_text: &str) -> String {
    plain_text
        .split("\n\n")
        .filter(|block| !block.trim().is_empty())
        .map(|block| format!("<p>{}</p>", escape_html_text(block.trim())))
        .collect::<Vec<_>>()
        .join("")
}

fn escape_html_text(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            other => out.push(other),
        }
    }
    out
}

fn escape_html_attr(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}

// ============================ DomainCommand builders ============================

/// Non-secret context required to turn a parsed newsletter into library events.
#[derive(Debug, Clone, Default)]
pub struct NewsletterImportOptions {
    /// Existing `sources.id` to attribute the newsletter to, when the message came from a source.
    pub source_id: Option<String>,
    /// Content-addressed blob (the raw `.eml`) backing this document, when already uploaded.
    pub blob_sha256: Option<String>,
    /// MIME type of the backing blob (defaults to `message/rfc822`).
    pub blob_mime: Option<String>,
    /// Byte length of the backing blob.
    pub blob_bytes: Option<u64>,
    /// Explicit revision id; derived deterministically when omitted.
    pub revision_id: Option<String>,
    /// BCP-47 language tag, when known.
    pub language: Option<String>,
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

fn short_hash(basis: &str) -> String {
    sha256_hex(basis.as_bytes())[..16].to_string()
}

/// Deterministic `doc_eml_<hash16>` identity: `Message-ID` first (stable across re-imports even if
/// the transport rewrites a byte), then the content-addressed blob hash, then the normalized body
/// hash.
pub fn newsletter_document_id(parsed: &ParsedNewsletterEmail, blob_sha256: Option<&str>) -> String {
    let basis = if let Some(message_id) = parsed
        .message_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        format!("mid:{}", message_id.to_ascii_lowercase())
    } else if let Some(blob) = blob_sha256.map(str::trim).filter(|value| !value.is_empty()) {
        format!("blob:{}", blob.to_ascii_lowercase())
    } else {
        format!("sha:{}", parsed.content_sha256)
    };
    format!("doc_eml_{}", short_hash(&basis))
}

/// Deterministic revision id derived from the document identity, the normalized body hash and the
/// backing blob hash so re-importing identical bytes is a LWW no-op.
pub fn newsletter_revision_id(
    document_id: &str,
    content_sha256: &str,
    blob_sha256: Option<&str>,
) -> String {
    format!(
        "rev_eml_{}",
        short_hash(&format!(
            "{document_id}:{content_sha256}:{}",
            blob_sha256.unwrap_or("-")
        ))
    )
}

/// Builds the `library_document_meta` projection row for a newsletter document.
pub fn build_newsletter_library_meta(
    parsed: &ParsedNewsletterEmail,
    options: &NewsletterImportOptions,
) -> LibraryDocumentMeta {
    let document_id = newsletter_document_id(parsed, options.blob_sha256.as_deref());
    let revision_id = options.revision_id.clone().unwrap_or_else(|| {
        newsletter_revision_id(
            &document_id,
            &parsed.content_sha256,
            options.blob_sha256.as_deref(),
        )
    });
    LibraryDocumentMeta {
        document_id,
        format: LibraryFormat::Email,
        blob_sha256: options.blob_sha256.clone(),
        blob_mime: Some(
            options
                .blob_mime
                .clone()
                .unwrap_or_else(|| "message/rfc822".to_string()),
        ),
        blob_bytes: options.blob_bytes,
        total_chapters: 1,
        linear_chapters: 1,
        toc: vec![newsletter_toc_entry(&parsed.subject)],
        language: options.language.clone(),
        isbn: None,
        publisher: None,
        revision_id,
        updated_at: parsed.published_at.unwrap_or(0),
    }
}

fn newsletter_toc_entry(subject: &str) -> TocEntry {
    TocEntry {
        title: subject.to_string(),
        chapter_index: 0,
        block_index: Some(0),
        level: 1,
        href: None,
    }
}

/// Builds the deterministic `ImportLibraryDocument` + `AttachLibraryChapter` batch for a parsed
/// newsletter.
///
/// The chapter is sliced on exact UTF-8 `char` boundaries so `parts.join("")` reconstructs the
/// normalized `plain_text` and the sanitized `content_html` byte-for-byte (Gate 1 H3). Every event
/// is measured after JSON serialization and kept `<= 192 KiB`.
pub fn build_newsletter_import_commands(
    parsed: &ParsedNewsletterEmail,
    options: &NewsletterImportOptions,
) -> LumiResult<Vec<DomainCommand>> {
    let document_id = newsletter_document_id(parsed, options.blob_sha256.as_deref());
    let revision_id = options.revision_id.clone().unwrap_or_else(|| {
        newsletter_revision_id(
            &document_id,
            &parsed.content_sha256,
            options.blob_sha256.as_deref(),
        )
    });
    let subject = parsed.subject.clone();
    let expected_char_count = u32::try_from(parsed.plain_text.chars().count()).map_err(|_| {
        LumiError::new(
            ErrorCode::QuotaExceeded,
            "Newsletter body exceeds the supported chapter length",
        )
    })?;

    let plain_bytes = parsed.plain_text.len();
    let html_bytes = parsed.content_html.len();
    // Conservative starting estimate: ~24 KiB of source per part keeps JSON well under 192 KiB even
    // when every HTML quote needs escaping; the measurement loop only ever grows the part count.
    let estimate = plain_bytes.saturating_add(html_bytes.saturating_mul(3) / 2);
    let mut part_count = (estimate / (24 * 1024)).clamp(1, MAX_CHAPTER_PARTS as usize);

    loop {
        let slices = slice_newsletter_chapter(
            &parsed.plain_text,
            &parsed.content_html,
            document_id.as_str(),
            revision_id.as_str(),
            subject.as_str(),
            &parsed.content_sha256,
            expected_char_count,
            part_count,
        )?;

        let attach: Vec<DomainCommand> = slices
            .iter()
            .enumerate()
            .map(
                |(part_index, (plain_part, html_part))| DomainCommand::AttachLibraryChapter {
                    document_id: document_id.clone(),
                    revision_id: revision_id.clone(),
                    chapter_index: 0,
                    part_index: part_index as u32,
                    total_parts: slices.len() as u32,
                    title: subject.clone(),
                    content_html_part: html_part.clone(),
                    plain_text_part: plain_part.clone(),
                    is_nonlinear: false,
                    source_href: None,
                    chapter_key: Some(format!("eml:0:{part_index}")),
                    expected_chapter_sha256: Some(parsed.content_sha256.clone()),
                    expected_char_count: Some(expected_char_count),
                },
            )
            .collect();

        let mut oversized = false;
        for command in &attach {
            if serde_json::to_vec(command)?.len() > MAX_LIBRARY_EVENT_JSON_BYTES {
                oversized = true;
                break;
            }
        }
        if !oversized {
            let mut commands = Vec::with_capacity(attach.len() + 1);
            commands.push(DomainCommand::ImportLibraryDocument {
                document_id: document_id.clone(),
                source_id: options.source_id.clone(),
                format: LibraryFormat::Email,
                title: subject.clone(),
                author: parsed.from_author.clone(),
                summary: parsed.summary.clone(),
                published_at: parsed.published_at.unwrap_or(0),
                blob_sha256: options.blob_sha256.clone(),
                blob_mime: Some(
                    options
                        .blob_mime
                        .clone()
                        .unwrap_or_else(|| "message/rfc822".to_string()),
                ),
                blob_bytes: options.blob_bytes,
                total_chapters: 1,
                linear_chapters: 1,
                toc: vec![newsletter_toc_entry(&subject)],
                language: options.language.clone(),
                isbn: None,
                publisher: None,
                revision_id: revision_id.clone(),
            });
            commands.extend(attach);
            return Ok(commands);
        }

        if part_count >= MAX_CHAPTER_PARTS as usize {
            return Err(LumiError::new(
                ErrorCode::QuotaExceeded,
                "Newsletter chapter cannot be sliced under the 192 KiB per-event limit",
            ));
        }
        part_count = (part_count.saturating_mul(2)).min(MAX_CHAPTER_PARTS as usize);
    }
}

/// Convenience wrapper mirroring `library::build_import_commands`: returns the projection metadata
/// row alongside the `ImportLibraryDocument` + `AttachLibraryChapter` batch so the shell crates can
/// dispatch every library format through one code path.
pub fn build_newsletter_import_batch(
    parsed: &ParsedNewsletterEmail,
    options: &NewsletterImportOptions,
) -> LumiResult<(LibraryDocumentMeta, Vec<DomainCommand>)> {
    let meta = build_newsletter_library_meta(parsed, options);
    let commands = build_newsletter_import_commands(parsed, options)?;
    Ok((meta, commands))
}

#[allow(clippy::too_many_arguments)]
fn slice_newsletter_chapter(
    plain_text: &str,
    content_html: &str,
    document_id: &str,
    revision_id: &str,
    title: &str,
    expected_sha256: &str,
    expected_char_count: u32,
    part_count: usize,
) -> LumiResult<Vec<(String, String)>> {
    let parts = part_count.max(1);
    let plain_cuts = monotonic_cuts(plain_text, parts, plain_cut_position);
    let html_cuts = monotonic_cuts(content_html, parts, html_cut_position);

    let mut slices = Vec::with_capacity(parts);
    for (index, window) in plain_cuts.windows(2).enumerate() {
        let plain_part = plain_text[window[0]..window[1]].to_string();
        let html_part = content_html[html_cuts[index]..html_cuts[index + 1]].to_string();
        slices.push((plain_part, html_part));
    }

    let joined_plain: String = slices.iter().map(|(plain, _)| plain.as_str()).collect();
    let joined_html: String = slices.iter().map(|(_, html)| html.as_str()).collect();
    if joined_plain != plain_text || joined_html != content_html {
        return Err(LumiError::new(
            ErrorCode::Internal,
            "Newsletter chapter slicing did not round-trip on char boundaries",
        ));
    }
    if !slices.is_empty() {
        let first_plain = &slices[0].0;
        if first_plain.is_empty() && !plain_text.is_empty() {
            return Err(LumiError::new(
                ErrorCode::Internal,
                "Newsletter chapter slicing produced an empty leading part",
            ));
        }
    }

    // Guard rail for callers that hand-roll their own commands: the expected chapter digest must
    // describe the exact normalized text being sliced.
    if chapter_content_sha256(plain_text) != expected_sha256 {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            format!(
                "Newsletter chapter digest mismatch for {document_id}/{revision_id} ({title}, {expected_char_count} chars)"
            ),
        ));
    }

    Ok(slices)
}

fn monotonic_cuts(text: &str, parts: usize, locate: fn(&str, usize) -> usize) -> Vec<usize> {
    let len = text.len();
    let mut cuts = Vec::with_capacity(parts + 1);
    cuts.push(0usize);
    for index in 1..parts {
        let target = len.saturating_mul(index) / parts;
        let mut cut = locate(text, target).min(len);
        let previous = cuts[cuts.len() - 1];
        if cut < previous {
            cut = previous;
        }
        cuts.push(cut);
    }
    cuts.push(len);
    cuts
}

fn next_char_boundary(text: &str, mut position: usize) -> usize {
    let len = text.len();
    if position >= len {
        return len;
    }
    while position < len && !text.is_char_boundary(position) {
        position += 1;
    }
    position
}

fn plain_cut_position(text: &str, target: usize) -> usize {
    let len = text.len();
    if target >= len {
        return len;
    }
    let start = next_char_boundary(text, target);
    let limit = start.saturating_add(400).min(len);
    let bytes = text.as_bytes();
    let mut probe = start;
    while probe + 1 < limit {
        if bytes[probe] == b'\n' && bytes[probe + 1] == b'\n' {
            return probe + 2;
        }
        probe += 1;
    }
    start
}

fn html_cut_position(text: &str, target: usize) -> usize {
    let len = text.len();
    if target >= len {
        return len;
    }
    let start = next_char_boundary(text, target);
    let limit = start.saturating_add(768).min(len);
    let bytes = text.as_bytes();
    let mut probe = start;
    while probe < limit {
        if probe > 0
            && probe < len
            && bytes[probe - 1] == b'>'
            && bytes[probe] == b'<'
            && text.is_char_boundary(probe)
        {
            return probe;
        }
        probe += 1;
    }
    start
}

// ============================ IMAP configuration (SecretVault-backed) ============================

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredImapConfig {
    host: String,
    port: u16,
    username: String,
    folder: String,
    use_tls: bool,
}

/// Origin-bound vault key for an IMAP password: `(host, port, username)` are all bound into the
/// key, so retargeting the mailbox to another host never reuses an existing credential (which
/// would otherwise exfiltrate the password to an attacker-controlled server).
pub fn imap_password_vault_key(host: &str, port: u16, username: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"lumi:imap:password:v1\0");
    hasher.update(normalize_host_str(host).as_bytes());
    hasher.update(b"\0");
    hasher.update(port.to_be_bytes());
    hasher.update(b"\0");
    hasher.update(username.trim().as_bytes());
    format!("imap.password.{}", hex::encode(hasher.finalize()))
}

fn validate_imap_identity(
    guard: &SsrfGuard,
    policy: AllowlistPolicy,
    host: &str,
    port: u16,
    username: &str,
    folder: &str,
    use_tls: bool,
) -> LumiResult<()> {
    if !use_tls {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "IMAP requires implicit TLS (port 993)",
        ));
    }
    let trimmed_host = host.trim();
    if trimmed_host.is_empty() || trimmed_host.len() > 253 {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "IMAP host is invalid",
        ));
    }
    if trimmed_host
        .chars()
        .any(|character| character.is_whitespace() || character.is_control())
        || trimmed_host.contains('/')
        || trimmed_host.contains('@')
        || trimmed_host.contains('?')
        || trimmed_host.contains('#')
    {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "IMAP host must be a bare hostname or IP literal",
        ));
    }
    if port == 0 {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "IMAP port must be between 1 and 65535",
        ));
    }
    if username.trim().is_empty() || username.len() > 320 {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "IMAP username is invalid",
        ));
    }
    if username.contains('\r') || username.contains('\n') {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "IMAP username must not contain line breaks",
        ));
    }
    if folder.trim().is_empty() || folder.len() > 255 {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "IMAP folder is invalid",
        ));
    }
    if folder
        .chars()
        .any(|character| character == '\r' || character == '\n' || character.is_control())
    {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "IMAP folder must not contain line breaks",
        ));
    }

    let probe_url = imap_probe_url(trimmed_host, port);
    guard.validate_url_syntax_with_policy(&probe_url, policy)?;
    Ok(())
}

fn imap_probe_url(host: &str, port: u16) -> String {
    let normalized = normalize_host_str(host);
    if normalized.parse::<std::net::Ipv6Addr>().is_ok() {
        format!("https://[{normalized}]:{port}/")
    } else {
        format!("https://{normalized}:{port}/")
    }
}

/// Validates and persists a non-secret IMAP configuration plus its origin-bound password.
///
/// Security invariants:
/// * plaintext IMAP is rejected outright (`use_tls` must be `true`);
/// * the host is validated through `SsrfGuard` with the caller's policy, so loopback / private /
///   cloud-metadata IMAP hosts are blocked under `AllowlistPolicy::PublicOnly`;
/// * the password is bound to `(host, port, username)`; changing any of them requires the password
///   to be re-supplied (the stale credential is removed from the vault).
pub fn save_imap_config(
    vault: &SecretVault,
    guard: &SsrfGuard,
    policy: AllowlistPolicy,
    req: &ConfigureImapRequest,
) -> LumiResult<ImapMailboxConfig> {
    let host = req.host.trim().to_string();
    let username = req.username.trim().to_string();
    let folder = req
        .folder
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("INBOX")
        .to_string();

    validate_imap_identity(
        guard,
        policy,
        &host,
        req.port,
        &username,
        &folder,
        req.use_tls,
    )?;

    let supplied_password = req
        .password
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let supplied_password_has_line_break = supplied_password
        .map(|password| password.contains('\r') || password.contains('\n'))
        .unwrap_or(false);
    if supplied_password_has_line_break {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "IMAP password must not contain line breaks",
        ));
    }

    let previous = load_imap_config(vault)?;
    let new_key = imap_password_vault_key(&host, req.port, &username);

    if let Some(password) = supplied_password {
        vault.put(&new_key, password)?;
        if let Some(previous) = &previous {
            let previous_key =
                imap_password_vault_key(&previous.host, previous.port, &previous.username);
            if previous_key != new_key {
                let _ = vault.remove(&previous_key)?;
            }
        }
    } else {
        let missing_secret = vault.get(&new_key)?.is_none();
        if missing_secret {
            let identity_changed = previous
                .as_ref()
                .map(|previous| {
                    imap_password_vault_key(&previous.host, previous.port, &previous.username)
                        != new_key
                })
                .unwrap_or(false);
            let message = if identity_changed {
                "Re-enter the IMAP password when changing host, port or username"
            } else {
                "IMAP password is required"
            };
            return Err(LumiError::new(ErrorCode::ValidationFailed, message));
        }
    }

    let stored = StoredImapConfig {
        host: host.clone(),
        port: req.port,
        username: username.clone(),
        folder: folder.clone(),
        use_tls: true,
    };
    vault.put(IMAP_CONFIG_VAULT_KEY, &serde_json::to_string(&stored)?)?;

    Ok(ImapMailboxConfig {
        host,
        port: req.port,
        username,
        folder,
        use_tls: true,
        has_secret: true,
    })
}

/// Loads the persisted IMAP configuration (never the password) from the `SecretVault`.
pub fn load_imap_config(vault: &SecretVault) -> LumiResult<Option<ImapMailboxConfig>> {
    let Some(raw) = vault.get(IMAP_CONFIG_VAULT_KEY)? else {
        return Ok(None);
    };
    if raw.trim().is_empty() {
        return Ok(None);
    }
    let stored: StoredImapConfig = serde_json::from_str(&raw)?;
    let password_key = imap_password_vault_key(&stored.host, stored.port, &stored.username);
    let has_secret = vault.get(password_key.as_str())?.is_some();
    Ok(Some(ImapMailboxConfig {
        host: stored.host,
        port: stored.port,
        username: stored.username,
        folder: stored.folder,
        use_tls: stored.use_tls,
        has_secret,
    }))
}

/// Loads the origin-bound IMAP password for an already-validated configuration.
pub fn load_imap_password(
    vault: &SecretVault,
    config: &ImapMailboxConfig,
) -> LumiResult<Option<String>> {
    let key = imap_password_vault_key(&config.host, config.port, &config.username);
    vault.get(key.as_str())
}

/// Removes the persisted IMAP configuration and its origin-bound credential.
pub fn clear_imap_config(vault: &SecretVault) -> LumiResult<()> {
    if let Some(previous) = load_imap_config(vault)? {
        let key = imap_password_vault_key(&previous.host, previous.port, &previous.username);
        let _ = vault.remove(&key)?;
    }
    let _ = vault.remove(IMAP_CONFIG_VAULT_KEY)?;
    Ok(())
}

// ============================ IMAP pull (TLS transport adapter) ============================

/// Blocking transport adapter so the TLS-plumbing lives in the shell crate while this crate owns
/// every parser, limit and sanitization rule. Unit tests implement this trait with mock RFC822
/// literals and never touch a socket.
pub trait ImapTransport: Send + 'static {
    fn fetch_raw_messages(
        &self,
        config: &ImapMailboxConfig,
        password: &str,
    ) -> LumiResult<Vec<Vec<u8>>>;
}

/// Validates the mailbox identity and pulls raw RFC822 messages off the async runtime threads.
pub async fn pull_imap_raw_messages<T: ImapTransport>(
    transport: T,
    config: &ImapMailboxConfig,
    password: &str,
) -> LumiResult<Vec<Vec<u8>>> {
    validate_imap_connection(config, password)?;
    let owned_config = config.clone();
    let owned_password = password.to_string();
    let result = tokio::task::spawn_blocking(move || {
        transport.fetch_raw_messages(&owned_config, &owned_password)
    })
    .await
    .map_err(|_| {
        LumiError::retryable(
            ErrorCode::FetchFailed,
            "IMAP worker task failed unexpectedly",
        )
    })?;

    result
        .map(limit_imap_messages)
        .map_err(|error| sanitize_imap_error(&error, password))
}

fn validate_imap_connection(config: &ImapMailboxConfig, password: &str) -> LumiResult<()> {
    if !config.use_tls {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "IMAP requires implicit TLS (port 993)",
        ));
    }
    if password.is_empty() {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "IMAP password is required",
        ));
    }
    if password.contains('\r') || password.contains('\n') {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "IMAP password must not contain line breaks",
        ));
    }
    let guard = SsrfGuard::default();
    let probe_url = imap_probe_url(&config.host, config.port);
    // Credentialed clients never honor operator allow-lists (Gate 1 H7).
    guard.validate_url_syntax_with_policy(&probe_url, AllowlistPolicy::PublicOnly)?;
    Ok(())
}

fn limit_imap_messages(messages: Vec<Vec<u8>>) -> Vec<Vec<u8>> {
    let mut accepted = Vec::new();
    for message in messages {
        if message.is_empty() {
            continue;
        }
        if message.len() > MAX_EML_BYTES {
            tracing::warn!(
                bytes = message.len(),
                "skipping IMAP message that exceeds the 8 MiB .eml limit"
            );
            continue;
        }
        if accepted.len() >= MAX_IMAP_MESSAGES {
            tracing::warn!(
                limit = MAX_IMAP_MESSAGES,
                "skipping IMAP messages beyond the per-pull message limit"
            );
            break;
        }
        accepted.push(message);
    }
    accepted
}

fn sanitize_imap_error(error: &LumiError, password: &str) -> LumiError {
    let code = if error.code() == ErrorCode::SsrfBlocked {
        ErrorCode::SsrfBlocked
    } else {
        ErrorCode::FetchFailed
    };
    let detail = match error {
        LumiError::Domain { message, .. } => message.clone(),
        other => other.to_string(),
    };
    let redacted = if password.is_empty() {
        detail
    } else {
        detail.replace(password, "***")
    };
    LumiError::retryable(code, format!("IMAP pull failed: {redacted}"))
}

fn imap_quote(value: &str) -> String {
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('"');
    for character in value.chars() {
        match character {
            '"' | '\\' => {
                quoted.push('\\');
                quoted.push(character);
            }
            c if c.is_control() => {}
            other => quoted.push(other),
        }
    }
    quoted.push('"');
    quoted
}

/// Extracts every `{n}` IMAP literal from a FETCH response, enforcing the 8 MiB per-literal and
/// per-pull message-count ceilings.
pub fn extract_imap_literals(raw: &[u8]) -> LumiResult<Vec<Vec<u8>>> {
    let mut literals: Vec<Vec<u8>> = Vec::new();
    let mut cursor = 0usize;
    while cursor < raw.len() {
        let Some(relative) = find_subslice(&raw[cursor..], b"{") else {
            break;
        };
        let open = cursor + relative;
        let Some(close_relative) = raw[open..]
            .iter()
            .position(|&byte| byte == b'}' || byte == b'\n')
        else {
            break;
        };
        let close = open + close_relative;
        if raw[close] != b'}' {
            cursor = close + 1;
            continue;
        }
        let size_token = String::from_utf8_lossy(&raw[open + 1..close])
            .trim()
            .trim_end_matches('+')
            .to_string();
        let Ok(size) = size_token.parse::<usize>() else {
            cursor = close + 1;
            continue;
        };
        if size > MAX_EML_BYTES {
            return Err(LumiError::new(
                ErrorCode::QuotaExceeded,
                format!("IMAP literal of {size} bytes exceeds the 8 MiB limit"),
            ));
        }
        let mut data_start = close + 1;
        if raw.get(data_start) == Some(&b'\r') {
            data_start += 1;
        }
        if raw.get(data_start) == Some(&b'\n') {
            data_start += 1;
        }
        let Some(data_end) = data_start.checked_add(size) else {
            return Err(LumiError::new(
                ErrorCode::ParseFailed,
                "Truncated IMAP literal payload",
            ));
        };
        if data_end > raw.len() {
            return Err(LumiError::new(
                ErrorCode::ParseFailed,
                "Truncated IMAP literal payload",
            ));
        }
        literals.push(raw[data_start..data_end].to_vec());
        if literals.len() > MAX_IMAP_MESSAGES {
            return Err(LumiError::new(
                ErrorCode::QuotaExceeded,
                format!("IMAP response contains more than {MAX_IMAP_MESSAGES} messages"),
            ));
        }
        cursor = data_end;
    }
    Ok(literals)
}

/// Minimal IMAP4rev1 puller over any `AsyncRead + AsyncWrite` byte stream (the shell crate supplies
/// the rustls-wrapped `TcpStream`). Credentials are quoted/escaped and never logged.
pub async fn pull_imap_raw_messages_over_stream<S>(
    stream: S,
    config: &ImapMailboxConfig,
    password: &str,
) -> LumiResult<Vec<Vec<u8>>>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    validate_imap_connection(config, password)?;
    let mut stream = stream;

    let greeting = read_imap_line(&mut stream).await?;
    let preauthenticated = greeting.starts_with("* PREAUTH");
    if !preauthenticated {
        if !greeting.starts_with("* OK") {
            return Err(LumiError::retryable(
                ErrorCode::FetchFailed,
                "IMAP server did not greet with an OK response",
            ));
        }
        let login = format!(
            "a1 LOGIN {} {}\r\n",
            imap_quote(&config.username),
            imap_quote(password)
        );
        write_imap_command(&mut stream, login.as_bytes()).await?;
        read_imap_tagged(&mut stream, "a1", MAX_IMAP_RESPONSE_BYTES).await?;
    }

    let select = format!("a2 SELECT {}\r\n", imap_quote(&config.folder));
    write_imap_command(&mut stream, select.as_bytes()).await?;
    read_imap_tagged(&mut stream, "a2", MAX_IMAP_RESPONSE_BYTES).await?;

    write_imap_command(&mut stream, b"a3 UID FETCH 1:* (BODY.PEEK[])\r\n").await?;
    let response = read_imap_tagged(&mut stream, "a3", MAX_IMAP_RESPONSE_BYTES).await?;
    let messages = extract_imap_literals(&response)?;

    // Best-effort polite logout; a failure here never invalidates the pulled batch.
    if stream.write_all(b"a4 LOGOUT\r\n").await.is_ok() {
        let _ = read_imap_tagged(&mut stream, "a4", 16 * 1024).await;
    }

    Ok(limit_imap_messages(messages))
}

async fn write_imap_command<S: AsyncWrite + Unpin>(
    stream: &mut S,
    command: &[u8],
) -> LumiResult<()> {
    stream
        .write_all(command)
        .await
        .map_err(|_| LumiError::retryable(ErrorCode::FetchFailed, "IMAP command could not be sent"))
}

async fn read_imap_line<S: AsyncRead + Unpin>(stream: &mut S) -> LumiResult<String> {
    let mut buffer: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        if let Some(position) = buffer.iter().position(|&byte| byte == b'\n') {
            let line = String::from_utf8_lossy(&buffer[..=position]).to_string();
            return Ok(line);
        }
        if buffer.len() > 64 * 1024 {
            return Err(LumiError::new(
                ErrorCode::QuotaExceeded,
                "IMAP greeting line exceeded the size limit",
            ));
        }
        let read = stream.read(&mut chunk).await.map_err(|_| {
            LumiError::retryable(ErrorCode::FetchFailed, "IMAP connection read failed")
        })?;
        if read == 0 {
            return Err(LumiError::retryable(
                ErrorCode::FetchFailed,
                "IMAP connection closed before the server responded",
            ));
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
}

async fn read_imap_tagged<S: AsyncRead + Unpin>(
    stream: &mut S,
    tag: &str,
    cap: usize,
) -> LumiResult<Vec<u8>> {
    let mut buffer: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        if let Some(position) = find_tagged_response(&buffer, tag) {
            let line_end = buffer[position..]
                .iter()
                .position(|&byte| byte == b'\n')
                .map(|offset| position + offset)
                .unwrap_or(buffer.len());
            let status_line = String::from_utf8_lossy(&buffer[position..line_end]).to_string();
            if !imap_status_is_ok(&status_line) {
                return Err(LumiError::retryable(
                    ErrorCode::FetchFailed,
                    format!("IMAP command {tag} was rejected: {}", status_line.trim()),
                ));
            }
            return Ok(buffer);
        }
        if buffer.len() > cap {
            return Err(LumiError::new(
                ErrorCode::QuotaExceeded,
                "IMAP response exceeded the size limit",
            ));
        }
        let read = stream.read(&mut chunk).await.map_err(|_| {
            LumiError::retryable(ErrorCode::FetchFailed, "IMAP connection read failed")
        })?;
        if read == 0 {
            return Err(LumiError::retryable(
                ErrorCode::FetchFailed,
                "IMAP connection closed before the command completed",
            ));
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
}

fn find_tagged_response(buffer: &[u8], tag: &str) -> Option<usize> {
    let mut pattern = Vec::with_capacity(tag.len() + 2);
    pattern.extend_from_slice(b"\n");
    pattern.extend_from_slice(tag.as_bytes());
    pattern.push(b' ');
    if buffer.starts_with(tag.as_bytes()) {
        return Some(0);
    }
    find_subslice(buffer, &pattern).map(|position| position + 1)
}

fn imap_status_is_ok(status_line: &str) -> bool {
    let mut tokens = status_line.split_whitespace();
    let _tag = tokens.next();
    tokens
        .next()
        .map(|status| status.eq_ignore_ascii_case("OK"))
        .unwrap_or(false)
}

/// Connects to the configured implicit-TLS IMAP server using SSRF-pinned DNS resolution and
/// WebPKI roots, pulls up to `MAX_IMAP_MESSAGES` RFC 822 messages, stores each `.eml` into the
/// tenant's `CasBlobStore`, and commits deterministic `ImportLibraryDocument` +
/// `AttachLibraryChapter` events into `store`.
pub async fn pull_imap_newsletters(
    store: Arc<UserStore>,
    cas: Arc<CasBlobStore>,
    vault: Arc<SecretVault>,
) -> LumiResult<ImapPullResponse> {
    let (config, password) = {
        let v = Arc::clone(&vault);
        tokio::task::spawn_blocking(move || -> LumiResult<(ImapMailboxConfig, String)> {
            let cfg = load_imap_config(&v)?.ok_or_else(|| {
                LumiError::new(ErrorCode::NotFound, "IMAP mailbox is not configured")
            })?;
            let pass = load_imap_password(&v, &cfg)?.ok_or_else(|| {
                LumiError::new(
                    ErrorCode::ValidationFailed,
                    "IMAP mailbox password is missing from SecretVault",
                )
            })?;
            Ok((cfg, pass))
        })
        .await
        .map_err(|e| {
            LumiError::new(ErrorCode::Internal, format!("IMAP vault task failed: {e}"))
        })??
    };

    validate_imap_connection(&config, &password)?;

    let normalized_host = normalize_host_str(&config.host);
    let resolved: Vec<std::net::SocketAddr> = tokio::time::timeout(
        Duration::from_secs(10),
        tokio::net::lookup_host((normalized_host.as_str(), config.port)),
    )
    .await
    .map_err(|_| LumiError::retryable(ErrorCode::FetchFailed, "IMAP DNS resolution timed out"))?
    .map_err(|_| {
        LumiError::retryable(
            ErrorCode::FetchFailed,
            "Unable to resolve IMAP mailbox host",
        )
    })?
    .collect();

    if resolved.is_empty() {
        return Err(LumiError::new(
            ErrorCode::SsrfBlocked,
            "IMAP mailbox host resolved to zero addresses",
        ));
    }
    for addr in &resolved {
        SsrfGuard::ensure_public_ip(addr.ip())?;
    }

    let mut last_connect_err = None;
    let mut tcp_opt = None;
    for addr in resolved {
        match tokio::time::timeout(
            Duration::from_secs(15),
            tokio::net::TcpStream::connect(addr),
        )
        .await
        {
            Ok(Ok(stream)) => {
                tcp_opt = Some(stream);
                break;
            }
            Ok(Err(e)) => last_connect_err = Some(e.to_string()),
            Err(_) => last_connect_err = Some("connection timed out".to_string()),
        }
    }
    let tcp = tcp_opt.ok_or_else(|| {
        LumiError::retryable(
            ErrorCode::FetchFailed,
            format!(
                "IMAP TCP connection failed: {}",
                last_connect_err.unwrap_or_else(|| "no reachable address".into())
            ),
        )
    })?;

    let mut root_store = rustls::RootCertStore::empty();
    root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    // Reuse the pure-Rust/ring crypto provider already linked by reqwest instead of pulling in aws-lc-sys.
    #[allow(deprecated)]
    let ring_provider = Arc::new(rustls::crypto::ring::default_provider());
    let tls_config = rustls::ClientConfig::builder_with_provider(ring_provider)
        .with_safe_default_protocol_versions()
        .map_err(|_| LumiError::new(ErrorCode::Internal, "Failed to configure IMAP TLS protocol"))?
        .with_root_certificates(root_store)
        .with_no_client_auth();

    let server_name = ServerName::try_from(normalized_host).map_err(|_| {
        LumiError::new(
            ErrorCode::ValidationFailed,
            "Invalid TLS server name for IMAP host",
        )
    })?;
    let connector = tokio_rustls::TlsConnector::from(Arc::new(tls_config));
    let tls_stream =
        tokio::time::timeout(Duration::from_secs(15), connector.connect(server_name, tcp))
            .await
            .map_err(|_| {
                LumiError::retryable(ErrorCode::FetchFailed, "IMAP TLS handshake timed out")
            })?
            .map_err(|_| {
                LumiError::retryable(ErrorCode::FetchFailed, "IMAP TLS handshake failed")
            })?;

    let raw_messages = tokio::time::timeout(
        Duration::from_secs(30),
        pull_imap_raw_messages_over_stream(tls_stream, &config, &password),
    )
    .await
    .map_err(|_| LumiError::retryable(ErrorCode::FetchFailed, "IMAP session timed out"))??;

    let fetched_messages = raw_messages.len();
    tokio::task::spawn_blocking(move || -> LumiResult<ImapPullResponse> {
        let mut imported_documents = 0usize;
        for raw_eml in raw_messages {
            let Ok(mut parsed) = parse_rfc822_eml(&raw_eml) else {
                continue;
            };
            if parsed.published_at.is_none() || parsed.published_at == Some(0) {
                parsed.published_at = Some(crate::db::now_ms());
            }
            let blob_meta = cas.put_verified_bytes(&store, &raw_eml, "message/rfc822")?;
            let opts = NewsletterImportOptions {
                source_id: None,
                blob_sha256: Some(blob_meta.sha256),
                blob_mime: Some("message/rfc822".to_string()),
                blob_bytes: Some(blob_meta.byte_length),
                revision_id: None,
                language: None,
            };
            let (meta, commands) = build_newsletter_import_batch(&parsed, &opts)?;
            let already_same = store
                .get_library_document_meta(&meta.document_id)?
                .is_some_and(|existing| existing.revision_id == meta.revision_id);
            if already_same {
                continue;
            }
            store.commit_events(EventActor::Scheduler, &commands)?;
            imported_documents += 1;
        }
        let head_seq = store.head_seq()?;
        Ok(ImapPullResponse {
            fetched_messages,
            imported_documents,
            head_seq,
        })
    })
    .await
    .map_err(|e| {
        LumiError::new(
            ErrorCode::Internal,
            format!("IMAP ingest worker failed: {e}"),
        )
    })?
}

#[cfg(test)]
mod tests {
    use super::*;

    const SUBJECT: &str = "每周通讯 — Issue #1";
    const SUBJECT_B64: &str = "5q+P5ZGo6YCa6K6vIOKAlCBJc3N1ZSAjMQ==";
    const PNG_BYTES: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x06\x00\x00\x00\x1f\x15\xc4\x89";

    fn multipart_newsletter_eml() -> Vec<u8> {
        let logo = B64_STANDARD.encode(PNG_BYTES);
        let mut raw = String::new();
        raw.push_str("From: =?UTF-8?Q?Alice_=E2=9C=93?= <alice@example.com>\r\n");
        raw.push_str("To: reader@example.com\r\n");
        raw.push_str("Subject: =?UTF-8?B?");
        raw.push_str(SUBJECT_B64);
        raw.push_str("?=\r\n");
        raw.push_str("Date: Tue, 03 Jun 2025 12:34:56 +0000\r\n");
        raw.push_str("Message-ID: <abc123@example.com>\r\n");
        raw.push_str("MIME-Version: 1.0\r\n");
        raw.push_str("Content-Type: multipart/mixed; boundary=\"outer\"\r\n");
        raw.push_str("\r\n");
        raw.push_str("--outer\r\n");
        raw.push_str("Content-Type: multipart/alternative; boundary=\"alt\"\r\n");
        raw.push_str("\r\n");
        raw.push_str("--alt\r\n");
        raw.push_str("Content-Type: text/plain; charset=\"utf-8\"\r\n");
        raw.push_str("Content-Transfer-Encoding: quoted-printable\r\n");
        raw.push_str("\r\n");
        raw.push_str("Plain fallback text\r\n");
        raw.push_str("--alt\r\n");
        raw.push_str("Content-Type: text/html; charset=\"utf-8\"\r\n");
        raw.push_str("Content-Transfer-Encoding: quoted-printable\r\n");
        raw.push_str("\r\n");
        raw.push_str("<h1>Weekly =E2=9C=93</h1>\r\n");
        raw.push_str("<style>body{display:none}</style>\r\n");
        raw.push_str("<svg onload=3D\"alert(1)\"><circle/></svg>\r\n");
        raw.push_str(
            "<p style=3D\"color:red\" onclick=3D\"alert(1)\">Hello=20world &amp; welcome</p>\r\n",
        );
        raw.push_str("<p>Soft=20break=20contin=\r\n");
        raw.push_str("ued here</p>\r\n");
        raw.push_str("<p><img src=3D\"cid:logo@newsletter\" alt=3D\"Logo\">");
        raw.push_str(
            "<img src=3D\"https://track.example/open.gif\" width=3D\"1\" height=3D\"1\"></p>\r\n",
        );
        raw.push_str("<img src=3D\"../api/v1/workspace\">\r\n");
        raw.push_str("<script>alert('xss')</script>\r\n");
        raw.push_str("<p><a href=3D\"https://example.com/x\">Read</a>");
        raw.push_str("<a href=3D\"javascript:alert(1)\">bad</a></p>\r\n");
        raw.push_str("--alt--\r\n");
        raw.push_str("--outer\r\n");
        raw.push_str("Content-Type: image/png\r\n");
        raw.push_str("Content-ID: <logo@newsletter>\r\n");
        raw.push_str("Content-Transfer-Encoding: base64\r\n");
        raw.push_str("\r\n");
        raw.push_str(&logo);
        raw.push_str("\r\n");
        raw.push_str("--outer--\r\n");
        raw.into_bytes()
    }

    #[test]
    fn parses_multipart_newsletter_and_strips_tracking_beacons() {
        let parsed = parse_rfc822_eml(&multipart_newsletter_eml()).expect("newsletter parses");

        assert_eq!(parsed.subject, SUBJECT);
        assert_eq!(parsed.message_id.as_deref(), Some("abc123@example.com"));
        assert_eq!(parsed.from_author.as_deref(), Some("Alice ✓"));
        let expected_published = DateTime::parse_from_rfc2822("Tue, 03 Jun 2025 12:34:56 +0000")
            .expect("valid date")
            .timestamp_millis();
        assert_eq!(parsed.published_at, Some(expected_published));

        // Inline `cid:` raster is preserved as a bounded `data:` URI.
        assert!(parsed.content_html.contains("data:image/png;base64,"));
        assert!(parsed.content_html.contains("alt=\"Logo\""));
        assert!(!parsed.content_html.contains("cid:"));

        // Every remote, relative or executable subresource is stripped.
        assert!(!parsed.content_html.contains("track.example"));
        assert!(!parsed.content_html.contains("api/v1"));
        assert!(!parsed.content_html.contains("<script"));
        assert!(!parsed.content_html.contains("alert("));
        assert!(!parsed.content_html.contains("onclick"));
        assert!(!parsed.content_html.contains("style="));
        assert!(!parsed.content_html.contains("<svg"));
        assert!(!parsed.content_html.contains("display:none"));
        assert!(!parsed.content_html.contains("javascript:"));
        assert!(!parsed.content_html.contains("<style"));

        // Clean structural markup survives, outbound links are hardened.
        assert!(parsed.content_html.contains("<h1>Weekly ✓</h1>"));
        assert!(parsed
            .content_html
            .contains("href=\"https://example.com/x\" rel=\"noopener noreferrer\""));

        // Quoted-Printable soft line breaks decode before text normalization.
        assert!(parsed.plain_text.contains("Soft break continued here"));
        assert!(parsed.plain_text.contains("Hello world & welcome"));
        assert!(parsed.plain_text.contains("Weekly ✓"));
        assert!(!parsed.plain_text.contains("Plain fallback text"));

        assert_eq!(parsed.content_sha256.len(), 64);
        assert_eq!(
            parsed.content_sha256,
            chapter_content_sha256(&parsed.plain_text)
        );
        assert_eq!(parsed.coordinates.chapter_index, 0);
        assert!(!parsed.coordinates.block_offsets.is_empty());
        assert!(!parsed.summary.is_empty());
    }

    #[test]
    fn decodes_iso_8859_1_plain_text_without_loss() {
        let mut raw =
            b"Subject: Latin\r\nContent-Type: text/plain; charset=iso-8859-1\r\nContent-Transfer-Encoding: 8bit\r\n\r\nCaf"
                .to_vec();
        raw.push(0xE9);
        raw.extend_from_slice(b" newsletter\r\n\r\nSecond paragraph\r\n");

        let parsed = parse_rfc822_eml(&raw).expect("latin-1 newsletter parses");
        assert!(parsed.plain_text.contains("Café newsletter"));
        assert!(parsed.content_html.contains("<p>Café newsletter</p>"));
        assert_eq!(parsed.coordinates.block_offsets.len(), 2);
        assert_eq!(parsed.message_id, None);
    }

    fn nested_mime_bomb(depth: usize) -> Vec<u8> {
        let mut inner = String::from("Content-Type: text/plain\r\n\r\nhello");
        for level in 0..depth {
            let boundary = format!("b{level}");
            inner = format!(
                "Content-Type: multipart/mixed; boundary=\"{boundary}\"\r\n\r\n--{boundary}\r\n{inner}\r\n--{boundary}--\r\n"
            );
        }
        format!("Subject: bomb\r\nMIME-Version: 1.0\r\n{inner}").into_bytes()
    }

    #[test]
    fn rejects_deeply_nested_mime_bomb() {
        let error = parse_rfc822_eml(&nested_mime_bomb(20)).expect_err("bomb must be rejected");
        assert!(
            matches!(
                error.code(),
                ErrorCode::ParseFailed | ErrorCode::QuotaExceeded
            ),
            "unexpected code {:?}",
            error.code()
        );
        // A legitimate 4-deep nesting still parses.
        let parsed = parse_rfc822_eml(&nested_mime_bomb(4)).expect("shallow nesting parses");
        assert!(parsed.plain_text.contains("hello"));
    }

    #[test]
    fn rejects_oversized_eml_and_never_drifts_sanitizer_output() {
        let oversized = vec![b'a'; MAX_EML_BYTES + 1];
        let error = parse_rfc822_eml(&oversized).expect_err("oversized eml must be rejected");
        assert_eq!(error.code(), ErrorCode::QuotaExceeded);

        // Second parse of identical bytes is fully deterministic (identical commands too).
        let first = parse_rfc822_eml(&multipart_newsletter_eml()).expect("first parse");
        let second = parse_rfc822_eml(&multipart_newsletter_eml()).expect("second parse");
        assert_eq!(first, second);
        assert_eq!(
            newsletter_document_id(&first, None),
            newsletter_document_id(&second, None)
        );
    }

    fn imap_request(
        host: &str,
        port: u16,
        password: Option<&str>,
        use_tls: bool,
    ) -> ConfigureImapRequest {
        ConfigureImapRequest {
            host: host.to_string(),
            port,
            username: "reader".to_string(),
            password: password.map(str::to_string),
            folder: None,
            use_tls,
        }
    }

    #[test]
    fn imap_config_requires_tls_and_blocks_ssrf_targets() {
        let dir = tempfile::tempdir().expect("temp dir");
        let vault = SecretVault::new(dir.path().join("secrets.json"));
        let guard = SsrfGuard::default();

        let plaintext = imap_request("mail.example.com", 143, Some("hunter2"), false);
        let error = save_imap_config(&vault, &guard, AllowlistPolicy::PublicOnly, &plaintext)
            .expect_err("plaintext IMAP must be rejected");
        assert_eq!(error.code(), ErrorCode::ValidationFailed);
        assert!(format!("{error}").contains("implicit TLS"));

        for host in ["169.254.169.254", "127.0.0.1", "10.0.0.9", "[::1]"] {
            let request = imap_request(host, 993, Some("hunter2"), true);
            let error = save_imap_config(&vault, &guard, AllowlistPolicy::PublicOnly, &request)
                .expect_err("internal IMAP host must be rejected");
            assert_eq!(
                error.code(),
                ErrorCode::SsrfBlocked,
                "host {host} not blocked"
            );
        }
        assert!(load_imap_config(&vault).expect("vault readable").is_none());

        // A public TLS mailbox is accepted and the password is never stored in the config JSON.
        let accepted = save_imap_config(
            &vault,
            &guard,
            AllowlistPolicy::PublicOnly,
            &imap_request("mail.example.com", 993, Some("hunter2"), true),
        )
        .expect("public TLS mailbox accepted");
        assert!(accepted.use_tls);
        assert!(accepted.has_secret);
        assert_eq!(accepted.folder, "INBOX");
        let stored_config = vault
            .get(IMAP_CONFIG_VAULT_KEY)
            .expect("vault readable")
            .expect("config stored");
        assert!(!stored_config.contains("hunter2"));

        // Operator allow-list can opt a loopback mailbox in, but never under PublicOnly.
        let guarded = SsrfGuard::new(["127.0.0.1:993"]);
        let loopback = imap_request("127.0.0.1", 993, Some("localpw"), true);
        assert!(
            save_imap_config(&vault, &guarded, AllowlistPolicy::PublicOnly, &loopback).is_err()
        );
        let allowlisted = save_imap_config(
            &vault,
            &guarded,
            AllowlistPolicy::PermitOperatorAllowlist,
            &loopback,
        )
        .expect("allow-listed loopback mailbox accepted");
        assert!(allowlisted.has_secret);
    }

    #[test]
    fn imap_password_is_bound_to_origin() {
        let dir = tempfile::tempdir().expect("temp dir");
        let vault = SecretVault::new(dir.path().join("secrets.json"));
        let guard = SsrfGuard::default();

        let first = save_imap_config(
            &vault,
            &guard,
            AllowlistPolicy::PublicOnly,
            &imap_request("mail.example.com", 993, Some("hunter2"), true),
        )
        .expect("initial config");
        assert_eq!(
            load_imap_password(&vault, &first).expect("password readable"),
            Some("hunter2".to_string())
        );

        let retargeted = imap_request("mail2.example.com", 993, None, true);
        let error = save_imap_config(&vault, &guard, AllowlistPolicy::PublicOnly, &retargeted)
            .expect_err("host change must demand a fresh password");
        assert_eq!(error.code(), ErrorCode::ValidationFailed);
        assert!(format!("{error}").contains("Re-enter the IMAP password"));

        let retargeted_with_password =
            imap_request("mail2.example.com", 993, Some("hunter3"), true);
        let second = save_imap_config(
            &vault,
            &guard,
            AllowlistPolicy::PublicOnly,
            &retargeted_with_password,
        )
        .expect("host change with password");
        assert_eq!(
            load_imap_password(&vault, &second).expect("password readable"),
            Some("hunter3".to_string())
        );
        // The credential for the previous origin is purged, not left behind.
        assert_eq!(
            vault
                .get(&imap_password_vault_key("mail.example.com", 993, "reader"))
                .expect("vault readable"),
            None
        );

        let port_change = imap_request("mail2.example.com", 1993, None, true);
        assert!(
            save_imap_config(&vault, &guard, AllowlistPolicy::PublicOnly, &port_change).is_err()
        );
        let mut username_change = imap_request("mail2.example.com", 993, None, true);
        username_change.username = "other".to_string();
        assert!(save_imap_config(
            &vault,
            &guard,
            AllowlistPolicy::PublicOnly,
            &username_change
        )
        .is_err());

        clear_imap_config(&vault).expect("config cleared");
        assert!(load_imap_config(&vault).expect("vault readable").is_none());
    }

    #[test]
    fn extracts_imap_literals_with_hard_limits() {
        let message = b"Subject: hi\r\n\r\nbody\r\n";
        let mut response =
            format!("* 1 FETCH (UID 7 BODY[] {{{}}}\r\n", message.len()).into_bytes();
        response.extend_from_slice(message);
        response.extend_from_slice(b")\r\n");

        let literals = extract_imap_literals(&response).expect("literal extracted");
        assert_eq!(literals.len(), 1);
        assert_eq!(literals[0], message.to_vec());

        let oversized = format!("* 1 FETCH (BODY[] {{{}}}\r\n", MAX_EML_BYTES + 1).into_bytes();
        let error = extract_imap_literals(&oversized).expect_err("oversized literal rejected");
        assert_eq!(error.code(), ErrorCode::QuotaExceeded);

        let truncated = b"* 1 FETCH (BODY[] {128}\r\nshort".to_vec();
        assert_eq!(
            extract_imap_literals(&truncated)
                .expect_err("truncated literal rejected")
                .code(),
            ErrorCode::ParseFailed
        );
    }

    #[derive(Default)]
    struct MockImapTransport {
        messages: Vec<Vec<u8>>,
        error: Option<String>,
    }

    impl ImapTransport for MockImapTransport {
        fn fetch_raw_messages(
            &self,
            _config: &ImapMailboxConfig,
            _password: &str,
        ) -> LumiResult<Vec<Vec<u8>>> {
            if let Some(message) = &self.error {
                return Err(LumiError::new(ErrorCode::FetchFailed, message.clone()));
            }
            Ok(self.messages.clone())
        }
    }

    fn imap_mailbox() -> ImapMailboxConfig {
        ImapMailboxConfig {
            host: "mail.example.com".to_string(),
            port: 993,
            username: "reader".to_string(),
            folder: "INBOX".to_string(),
            use_tls: true,
            has_secret: true,
        }
    }

    #[tokio::test]
    async fn pull_validates_config_limits_messages_and_redacts_secrets() {
        let config = imap_mailbox();
        let pulled = pull_imap_raw_messages(
            MockImapTransport {
                messages: vec![b"Subject: a\r\n\r\nbody".to_vec(), Vec::new()],
                error: None,
            },
            &config,
            "s3cret",
        )
        .await
        .expect("mock pull succeeds");
        assert_eq!(pulled.len(), 1, "empty messages are dropped");

        let failing = MockImapTransport {
            messages: Vec::new(),
            error: Some("auth failed for user reader with s3cret".to_string()),
        };
        let error = pull_imap_raw_messages(failing, &config, "s3cret")
            .await
            .expect_err("transport error surfaces");
        assert_eq!(error.code(), ErrorCode::FetchFailed);
        let rendered = format!("{error}");
        assert!(!rendered.contains("s3cret"), "password leaked: {rendered}");
        assert!(rendered.contains("***"));

        let mut insecure = config.clone();
        insecure.use_tls = false;
        assert_eq!(
            pull_imap_raw_messages(MockImapTransport::default(), &insecure, "s3cret")
                .await
                .expect_err("plaintext IMAP refused")
                .code(),
            ErrorCode::ValidationFailed
        );
    }

    #[tokio::test]
    async fn pulls_imap_literals_over_stream() {
        let message = b"Subject: streamed\r\n\r\nbody from imap\r\n".to_vec();
        let (client, server) = tokio::io::duplex(64 * 1024);
        let server_message = message.clone();
        let server_task = tokio::spawn(async move {
            let mut server = server;
            let mut buffer = [0u8; 1024];
            server
                .write_all(b"* OK IMAP4rev1 ready\r\n")
                .await
                .expect("greeting");
            loop {
                let read = server.read(&mut buffer).await.expect("command read");
                if read == 0 {
                    break;
                }
                let command = String::from_utf8_lossy(&buffer[..read]).to_string();
                if command.starts_with("a1 ") {
                    server
                        .write_all(b"a1 OK LOGIN completed\r\n")
                        .await
                        .expect("login");
                } else if command.starts_with("a2 ") {
                    server
                        .write_all(b"a2 OK [READ-WRITE] SELECT completed\r\n")
                        .await
                        .expect("select");
                } else if command.starts_with("a3 ") {
                    let fetch = format!("* 1 FETCH (UID 7 BODY[] {{{}}}\r\n", server_message.len());
                    server.write_all(fetch.as_bytes()).await.expect("fetch");
                    server.write_all(&server_message).await.expect("literal");
                    server
                        .write_all(b")\r\na3 OK FETCH completed\r\n")
                        .await
                        .expect("fetch done");
                } else if command.starts_with("a4 ") {
                    server
                        .write_all(b"a4 OK LOGOUT completed\r\n")
                        .await
                        .expect("logout");
                    break;
                }
            }
        });

        let messages = pull_imap_raw_messages_over_stream(client, &imap_mailbox(), "s3cret")
            .await
            .expect("stream pull succeeds");
        server_task.await.expect("server task");
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0], message);
    }

    #[test]
    fn newsletter_commands_slice_chapter_on_char_boundaries() {
        let mut raw_plain = String::new();
        for index in 0..400 {
            raw_plain.push_str(&format!(
                "Paragraph {index}: 每周通讯 —— deterministic slicing keeps the round trip exact.\n\n"
            ));
        }
        let plain_text = normalize_plain_text(&raw_plain);
        let mut content_html = String::new();
        for block in plain_text.split("\n\n") {
            content_html.push_str(&format!("<p>{}</p>", escape_html_text(block)));
        }
        let parsed = ParsedNewsletterEmail {
            message_id: Some("sliced@example.com".to_string()),
            subject: "Sliced newsletter".to_string(),
            from_author: Some("Alice".to_string()),
            published_at: Some(1_700_000_000),
            summary: "Sliced".to_string(),
            content_html: content_html.clone(),
            plain_text: plain_text.clone(),
            content_sha256: chapter_content_sha256(&plain_text),
            coordinates: build_coordinates(0, &plain_text),
        };

        let options = NewsletterImportOptions {
            blob_sha256: Some("b".repeat(64)),
            blob_mime: None,
            ..NewsletterImportOptions::default()
        };
        let commands = build_newsletter_import_commands(&parsed, &options).expect("commands build");
        assert!(matches!(
            commands[0],
            DomainCommand::ImportLibraryDocument {
                total_chapters: 1,
                linear_chapters: 1,
                format: LibraryFormat::Email,
                ..
            }
        ));

        let mut parts: Vec<(String, String, u32)> = Vec::new();
        for command in &commands[1..] {
            match command {
                DomainCommand::AttachLibraryChapter {
                    plain_text_part,
                    content_html_part,
                    total_parts,
                    chapter_index,
                    is_nonlinear,
                    expected_chapter_sha256,
                    expected_char_count,
                    ..
                } => {
                    assert_eq!(*chapter_index, 0);
                    assert!(!*is_nonlinear);
                    assert_eq!(
                        expected_chapter_sha256.as_deref(),
                        Some(parsed.content_sha256.as_str())
                    );
                    assert_eq!(
                        *expected_char_count,
                        Some(u32::try_from(plain_text.chars().count()).expect("fits"))
                    );
                    parts.push((
                        plain_text_part.clone(),
                        content_html_part.clone(),
                        *total_parts,
                    ));
                }
                other => panic!("unexpected command {other:?}"),
            }
            assert!(
                serde_json::to_vec(command).expect("serializes").len()
                    <= MAX_LIBRARY_EVENT_JSON_BYTES
            );
        }
        assert!(parts.len() > 1, "long newsletter needs multiple parts");
        assert_eq!(parts.len(), parts[0].2 as usize);
        let joined_plain: String = parts.iter().map(|(plain, _, _)| plain.as_str()).collect();
        let joined_html: String = parts.iter().map(|(_, html, _)| html.as_str()).collect();
        assert_eq!(joined_plain, plain_text, "plain parts must join(\"\")");
        assert_eq!(joined_html, content_html, "html parts must join(\"\")");

        let meta = build_newsletter_library_meta(&parsed, &options);
        assert_eq!(meta.total_chapters, 1);
        assert_eq!(meta.linear_chapters, 1);
        assert_eq!(meta.format, LibraryFormat::Email);
        assert_eq!(meta.toc.len(), 1);
        assert_eq!(meta.toc[0].chapter_index, 0);
    }
}
