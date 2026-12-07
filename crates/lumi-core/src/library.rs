//! Hardened parsers for EPUB 2/3, PDF, and Markdown library documents, plus
//! deterministic multi-chapter `DomainCommand` slicing (`Gate 1` H3, H8, H9, H10, M9).

use std::collections::{HashMap, HashSet};
use std::io::{Cursor, Read};

use base64::engine::general_purpose::{
    STANDARD as BASE64_STANDARD, STANDARD_NO_PAD as BASE64_NO_PAD,
};
use base64::Engine;
use lopdf::{Dictionary as PdfDictionary, Document as PdfDocument, Object as PdfObject, ObjectId};
use pulldown_cmark::{
    Event as MdEvent, HeadingLevel, Options as MdOptions, Parser as MdParser, Tag as MdTag,
    TagEnd as MdTagEnd,
};
use quick_xml::events::{BytesStart, Event as XmlEvent};
use quick_xml::Reader as XmlReader;
use scraper::{ElementRef, Html, Node, Selector};
use sha2::{Digest, Sha256};
use url::Url;
use zip::ZipArchive;

use crate::blobs::CasBlobStore;
use crate::coordinates::{build_coordinates, chapter_content_sha256, normalize_plain_text};
use crate::db::user::UserStore;
use crate::error::{ErrorCode, LumiError, LumiResult};
use crate::mailbox::{build_newsletter_import_batch, parse_rfc822_eml, NewsletterImportOptions};
use crate::models::{
    DocumentCoordinates, DomainCommand, EventActor, ImportLibraryFileRequest,
    ImportLibraryFileResponse, LibraryDocumentMeta, LibraryFormat, SourceKind, TocEntry, ViewMode,
};
use crate::readability::make_excerpt;

pub const LIBRARY_PARSER_VERSION: u32 = 1;
pub const MAX_ARCHIVE_BYTES: usize = 200 * 1024 * 1024;
pub const MAX_ZIP_ENTRIES: usize = 4_096;
pub const MAX_CHAPTERS_PER_BOOK: usize = 5_000;
pub const MAX_SINGLE_EVENT_JSON_BYTES: usize = 192 * 1024;

const MAX_XML_OR_HTML_ENTRY_BYTES: usize = 8 * 1024 * 1024;
const MAX_IMAGE_ENTRY_BYTES: usize = 256 * 1024;
const MAX_CHAPTER_IMAGES_TOTAL_BYTES: usize = 2 * 1024 * 1024;
const MAX_BOOK_CACHED_IMAGES_BYTES: usize = 32 * 1024 * 1024;
const MAX_ZIP_INFLATION_RATIO: u64 = 100;
const ZIP_RATIO_GRACE_BYTES: u64 = 64 * 1024;
const MAX_DOM_DEPTH: usize = 128;
const MAX_DOM_NODES: usize = 50_000;
const MAX_XML_DEPTH: usize = 128;
const MAX_PDF_NESTING_DEPTH: usize = 64;
const MAX_PDF_OBJECT_WALK_DEPTH: usize = 256;
const MAX_PDF_OBJECTS: usize = 50_000;
const MAX_PDF_STREAM_BYTES: usize = 200 * 1024 * 1024;
const MAX_PDF_PAGE_STREAM_BYTES: usize = 32 * 1024 * 1024;
const MAX_PDF_OUTLINE_DEPTH: u32 = 16;
const MAX_PARTS_PER_CHAPTER: usize = 1_024;
const TARGET_PART_SLICE_BYTES: usize = 60 * 1024;
const MAX_TOC_ENTRIES: usize = 5_000;
const MAX_ANCHOR_ID_LEN: usize = 128;
const MAX_CHAPTER_KEY_LEN: usize = 256;

const FORBIDDEN_BOOK_TAGS: &[&str] = &[
    "script", "style", "noscript", "svg", "iframe", "object", "embed", "applet", "form", "input",
    "button", "select", "textarea", "canvas", "base", "link", "meta", "template", "head", "title",
    "source", "track", "audio", "video", "frame", "frameset", "param", "portal",
];

const DANGEROUS_PDF_KEYS: &[&[u8]] = &[
    b"JS",
    b"JavaScript",
    b"OpenAction",
    b"AA",
    b"Launch",
    b"SubmitForm",
    b"ImportData",
    b"RichMedia",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedChapter {
    pub chapter_index: u32,
    pub title: String,
    pub content_html: String,
    pub plain_text: String,
    pub content_sha256: String,
    pub is_nonlinear: bool,
    pub source_href: Option<String>,
    pub chapter_key: String,
    pub coordinates: DocumentCoordinates,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedLibraryBook {
    pub format: LibraryFormat,
    pub title: String,
    pub author: Option<String>,
    pub summary: String,
    pub language: Option<String>,
    pub isbn: Option<String>,
    pub publisher: Option<String>,
    pub toc: Vec<TocEntry>,
    pub chapters: Vec<ParsedChapter>,
    pub stripped_dangerous_actions: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SanitizedChapterHtml {
    pub content_html: String,
    pub plain_text: String,
    pub coordinates: DocumentCoordinates,
}

fn parse_failed(message: impl Into<String>) -> LumiError {
    LumiError::new(ErrorCode::ParseFailed, message)
}

fn quota_exceeded(message: impl Into<String>) -> LumiError {
    LumiError::new(ErrorCode::QuotaExceeded, message)
}

fn validation_failed(message: impl Into<String>) -> LumiError {
    LumiError::new(ErrorCode::ValidationFailed, message)
}

// ==================== XML DOCTYPE / XXE GUARD & ENTITY NORMALIZATION (H8) ====================

/// Rejects `<!ENTITY` declarations and internal DTD subsets (`[` inside `<!DOCTYPE ...>`), while
/// allowing standard EPUB 2 `<!DOCTYPE html PUBLIC ...>` declarations (external DTDs are never
/// fetched by `quick-xml` or `scraper`).
pub fn reject_dangerous_xml_dtd(raw_xml: &str) -> LumiResult<()> {
    let bytes = raw_xml.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    while i < len {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if bytes[i..].starts_with(b"<!--") {
            let Some(rel_end) = find_subslice(&bytes[i + 4..], b"-->") else {
                return Err(parse_failed("Unterminated XML comment"));
            };
            i = i + 4 + rel_end + 3;
            continue;
        }
        if starts_with_ascii_ci(&bytes[i..], b"<![CDATA[") {
            let Some(rel_end) = find_subslice(&bytes[i + 9..], b"]]>") else {
                return Err(parse_failed("Unterminated XML CDATA section"));
            };
            i = i + 9 + rel_end + 3;
            continue;
        }
        if starts_with_ascii_ci(&bytes[i..], b"<!ENTITY") {
            let next = bytes.get(i + 8).copied();
            if next.is_none_or(|b| !b.is_ascii_alphanumeric() && b != b'_' && b != b'-') {
                return Err(parse_failed(
                    "XML entity declarations (<!ENTITY) are forbidden",
                ));
            }
        }
        if starts_with_ascii_ci(&bytes[i..], b"<!DOCTYPE") {
            let next = bytes.get(i + 9).copied();
            if next.is_some_and(|b| b.is_ascii_whitespace() || b == b'[' || b == b'>') {
                let mut j = i + 9;
                let mut quote: Option<u8> = None;
                let mut closed = false;
                while j < len {
                    let b = bytes[j];
                    if let Some(q) = quote {
                        if b == q {
                            quote = None;
                        }
                    } else {
                        match b {
                            b'"' | b'\'' => quote = Some(b),
                            b'[' => {
                                return Err(parse_failed(
                                    "XML internal DTD subsets inside <!DOCTYPE> are forbidden",
                                ));
                            }
                            b'<' => {
                                return Err(parse_failed(
                                    "Nested declarations inside <!DOCTYPE> are forbidden",
                                ));
                            }
                            b'>' => {
                                j += 1;
                                closed = true;
                                break;
                            }
                            _ => {}
                        }
                    }
                    j += 1;
                }
                if !closed {
                    return Err(parse_failed("Unterminated XML DOCTYPE declaration"));
                }
                i = j;
                continue;
            }
        }
        i += 1;
    }

    Ok(())
}

/// Replaces common XHTML 1.1 named entities with their Unicode characters in a single linear pass,
/// preserving the five core XML entities (`&amp;`, `&lt;`, `&gt;`, `&quot;`, `&apos;`) untouched.
pub fn normalize_xhtml_named_entities(raw: &str) -> String {
    if !raw.contains('&') {
        return raw.to_string();
    }
    let bytes = raw.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0usize;
    let mut copy_from = 0usize;

    while i < len {
        if bytes[i] == b'&' {
            let name_start = i + 1;
            let limit = (name_start + 12).min(len);
            let mut j = name_start;
            while j < limit && bytes[j].is_ascii_alphanumeric() {
                j += 1;
            }
            if j > name_start && j < len && bytes[j] == b';' {
                if let Some(replacement) = lookup_xhtml_named_entity(&raw[name_start..j]) {
                    out.push_str(&raw[copy_from..i]);
                    out.push_str(replacement);
                    i = j + 1;
                    copy_from = i;
                    continue;
                }
            }
        }
        i += 1;
    }

    out.push_str(&raw[copy_from..len]);
    out
}

fn lookup_xhtml_named_entity(name: &str) -> Option<&'static str> {
    match name {
        "nbsp" => Some("\u{00A0}"),
        "mdash" => Some("\u{2014}"),
        "ndash" => Some("\u{2013}"),
        "ldquo" => Some("\u{201C}"),
        "rdquo" => Some("\u{201D}"),
        "lsquo" => Some("\u{2018}"),
        "rsquo" => Some("\u{2019}"),
        "hellip" => Some("\u{2026}"),
        "copy" => Some("\u{00A9}"),
        "reg" => Some("\u{00AE}"),
        "trade" => Some("\u{2122}"),
        "bull" => Some("\u{2022}"),
        "middot" => Some("\u{00B7}"),
        "sect" => Some("\u{00A7}"),
        "para" => Some("\u{00B6}"),
        "deg" => Some("\u{00B0}"),
        "plusmn" => Some("\u{00B1}"),
        "times" => Some("\u{00D7}"),
        "divide" => Some("\u{00F7}"),
        "laquo" => Some("\u{00AB}"),
        "raquo" => Some("\u{00BB}"),
        "ensp" => Some("\u{2002}"),
        "emsp" => Some("\u{2003}"),
        "thinsp" => Some("\u{2009}"),
        "shy" => Some("\u{00AD}"),
        "zwj" => Some("\u{200D}"),
        "zwnj" => Some("\u{200C}"),
        "minus" => Some("\u{2212}"),
        "euro" => Some("\u{20AC}"),
        "pound" => Some("\u{00A3}"),
        "yen" => Some("\u{00A5}"),
        "cent" => Some("\u{00A2}"),
        "dagger" => Some("\u{2020}"),
        "Dagger" => Some("\u{2021}"),
        "prime" => Some("\u{2032}"),
        "Prime" => Some("\u{2033}"),
        "sbquo" => Some("\u{201A}"),
        "bdquo" => Some("\u{201E}"),
        "lsaquo" => Some("\u{2039}"),
        "rsaquo" => Some("\u{203A}"),
        "permil" => Some("\u{2030}"),
        "larr" => Some("\u{2190}"),
        "rarr" => Some("\u{2192}"),
        "uarr" => Some("\u{2191}"),
        "darr" => Some("\u{2193}"),
        "frac12" => Some("\u{00BD}"),
        "frac14" => Some("\u{00BC}"),
        "frac34" => Some("\u{00BE}"),
        _ => None,
    }
}

fn starts_with_ascii_ci(haystack: &[u8], needle_upper: &[u8]) -> bool {
    if haystack.len() < needle_upper.len() {
        return false;
    }
    haystack[..needle_upper.len()]
        .iter()
        .zip(needle_upper.iter())
        .all(|(h, n)| h.to_ascii_uppercase() == *n)
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn decode_text_bytes(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(rest).into_owned();
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(u16::from_be_bytes)
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(u16::from_le_bytes)
            .collect();
        return String::from_utf16_lossy(&units);
    }
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(_) => String::from_utf8_lossy(bytes).into_owned(),
    }
}

// ==================== ITERATIVE HTML CHAPTER SANITIZER (H9) ====================

enum RenderOp<'a> {
    Text(&'a str),
    EnterElement {
        el: ElementRef<'a>,
        depth: usize,
    },
    ExitElement {
        close_tag: Option<&'static str>,
        is_block: bool,
        append_cell_space: bool,
    },
}

struct SanitizeContext<'a> {
    current_href: Option<&'a str>,
    chapter_href_map: Option<&'a HashMap<String, u32>>,
    inline_images: Option<&'a HashMap<String, (String, Vec<u8>)>>,
    image_bytes_used: usize,
}

/// Sanitizes untrusted EPUB XHTML or Markdown-rendered HTML using an iterative explicit-stack DOM
/// walk (`MAX_DOM_DEPTH = 128`, `MAX_DOM_NODES = 50_000`), stripping dangerous tags, `on*`
/// handlers, `style` attributes, external tracking URLs, and unresolved relative subresources.
pub fn sanitize_book_chapter_html(
    raw_html: &str,
    chapter_index: u32,
    current_href: Option<&str>,
    chapter_href_map: Option<&HashMap<String, u32>>,
    inline_images: Option<&HashMap<String, (String, Vec<u8>)>>,
) -> SanitizedChapterHtml {
    if raw_html.trim().is_empty() {
        let coordinates = build_coordinates(chapter_index, "");
        return SanitizedChapterHtml {
            content_html: String::new(),
            plain_text: String::new(),
            coordinates,
        };
    }

    let normalized = normalize_xhtml_named_entities(raw_html);
    let looks_like_doc = contains_ascii_ci(normalized.as_bytes(), b"<body")
        || contains_ascii_ci(normalized.as_bytes(), b"<html");

    let mut ctx = SanitizeContext {
        current_href,
        chapter_href_map,
        inline_images,
        image_bytes_used: 0,
    };
    let mut html_out = String::new();
    let mut text_blocks: Vec<String> = Vec::new();
    let mut inline_acc = String::new();

    if looks_like_doc {
        let doc = Html::parse_document(&normalized);
        let root = Selector::parse("body")
            .ok()
            .and_then(|sel| doc.select(&sel).next())
            .unwrap_or_else(|| doc.root_element());
        render_sanitized_children(
            root,
            &mut ctx,
            &mut html_out,
            &mut text_blocks,
            &mut inline_acc,
        );
    } else {
        let fragment = Html::parse_fragment(&normalized);
        render_sanitized_children(
            fragment.root_element(),
            &mut ctx,
            &mut html_out,
            &mut text_blocks,
            &mut inline_acc,
        );
    }
    flush_inline_block(&mut inline_acc, &mut text_blocks);

    let plain_text = normalize_plain_text(&text_blocks.join("\n\n"));
    let content_html = if html_out.trim().is_empty() && !plain_text.is_empty() {
        plain_text_to_paragraphs_html(&plain_text)
    } else {
        html_out.trim().to_string()
    };
    let coordinates = build_coordinates(chapter_index, &plain_text);

    SanitizedChapterHtml {
        content_html,
        plain_text,
        coordinates,
    }
}

fn render_sanitized_children<'a>(
    root: ElementRef<'a>,
    ctx: &mut SanitizeContext<'_>,
    html_out: &mut String,
    text_blocks: &mut Vec<String>,
    inline_acc: &mut String,
) {
    let mut stack: Vec<RenderOp<'a>> = Vec::new();
    push_children_reversed(&mut stack, root, 0);

    let mut visited = 0usize;
    while let Some(op) = stack.pop() {
        visited += 1;
        if visited > MAX_DOM_NODES {
            // Drain pending closing tags so emitted HTML remains balanced even after truncation.
            if let RenderOp::ExitElement {
                close_tag,
                is_block,
                ..
            } = op
            {
                emit_close_tag(close_tag, is_block, html_out, text_blocks, inline_acc);
            }
            while let Some(rem) = stack.pop() {
                if let RenderOp::ExitElement {
                    close_tag,
                    is_block,
                    ..
                } = rem
                {
                    emit_close_tag(close_tag, is_block, html_out, text_blocks, inline_acc);
                }
            }
            break;
        }

        match op {
            RenderOp::Text(raw) => {
                html_out.push_str(&escape_html_text(raw));
                inline_acc.push_str(raw);
            }
            RenderOp::ExitElement {
                close_tag,
                is_block,
                append_cell_space,
            } => {
                if append_cell_space && !inline_acc.ends_with(char::is_whitespace) {
                    inline_acc.push(' ');
                }
                emit_close_tag(close_tag, is_block, html_out, text_blocks, inline_acc);
            }
            RenderOp::EnterElement { el, depth } => {
                let val = el.value();
                let tag = val.name();
                if FORBIDDEN_BOOK_TAGS.contains(&tag) {
                    continue;
                }
                if tag == "br" {
                    html_out.push_str("<br>");
                    flush_inline_block(inline_acc, text_blocks);
                    continue;
                }
                if tag == "hr" {
                    html_out.push_str("<hr>");
                    flush_inline_block(inline_acc, text_blocks);
                    continue;
                }
                if tag == "img" {
                    if let Some(raw_src) = val.attr("src") {
                        if let Some(safe_data_uri) = resolve_chapter_img_src(raw_src, ctx) {
                            html_out.push_str("<img src=\"");
                            html_out.push_str(&escape_html_attr(&safe_data_uri));
                            html_out.push('"');
                            if let Some(alt) =
                                val.attr("alt").map(str::trim).filter(|a| !a.is_empty())
                            {
                                html_out.push_str(" alt=\"");
                                html_out.push_str(&escape_html_attr(alt));
                                html_out.push('"');
                            }
                            html_out.push('>');
                        }
                    }
                    continue;
                }

                let is_block = is_book_block_tag(tag);
                if is_block {
                    flush_inline_block(inline_acc, text_blocks);
                }

                let safe_id = val
                    .attr("id")
                    .or_else(|| if tag == "a" { val.attr("name") } else { None })
                    .and_then(sanitize_anchor_id);

                let emitted_tag = if depth < MAX_DOM_DEPTH {
                    if tag == "span" {
                        safe_id.as_ref().map(|_| "span")
                    } else {
                        map_allowed_book_tag(tag)
                    }
                } else {
                    None
                };

                if let Some(out_tag) = emitted_tag {
                    html_out.push('<');
                    html_out.push_str(out_tag);
                    if let Some(ref id_val) = safe_id {
                        html_out.push_str(" id=\"");
                        html_out.push_str(id_val);
                        html_out.push('"');
                    }
                    if out_tag == "a" {
                        if let Some(raw_href) = val.attr("href") {
                            match sanitize_chapter_link(
                                raw_href,
                                ctx.current_href,
                                ctx.chapter_href_map,
                            ) {
                                Some(SanitizedLink::Fragment(frag)) => {
                                    html_out.push_str(" href=\"");
                                    html_out.push_str(&escape_html_attr(&frag));
                                    html_out.push('"');
                                }
                                Some(SanitizedLink::InternalChapter {
                                    href,
                                    chapter_index,
                                }) => {
                                    html_out.push_str(" href=\"");
                                    html_out.push_str(&escape_html_attr(&href));
                                    html_out.push_str("\" data-lumi-chapter=\"");
                                    html_out.push_str(&chapter_index.to_string());
                                    html_out.push('"');
                                }
                                Some(SanitizedLink::External(url)) => {
                                    html_out.push_str(" href=\"");
                                    html_out.push_str(&escape_html_attr(&url));
                                    html_out.push_str("\" rel=\"noopener noreferrer\"");
                                }
                                None => {}
                            }
                        }
                    }
                    html_out.push('>');
                }

                let append_cell_space = matches!(tag, "td" | "th" | "dt");
                stack.push(RenderOp::ExitElement {
                    close_tag: emitted_tag,
                    is_block,
                    append_cell_space,
                });
                push_children_reversed(&mut stack, el, depth.saturating_add(1));
            }
        }
    }
}

fn emit_close_tag(
    close_tag: Option<&'static str>,
    is_block: bool,
    html_out: &mut String,
    text_blocks: &mut Vec<String>,
    inline_acc: &mut String,
) {
    if let Some(out_tag) = close_tag {
        html_out.push_str("</");
        html_out.push_str(out_tag);
        html_out.push('>');
    }
    if is_block {
        flush_inline_block(inline_acc, text_blocks);
    }
}

fn push_children_reversed<'a>(
    stack: &mut Vec<RenderOp<'a>>,
    parent: ElementRef<'a>,
    child_depth: usize,
) {
    let start_idx = stack.len();
    for child in parent.children() {
        if let Node::Text(text) = child.value() {
            stack.push(RenderOp::Text(text.as_ref()));
        } else if let Some(child_el) = ElementRef::wrap(child) {
            stack.push(RenderOp::EnterElement {
                el: child_el,
                depth: child_depth,
            });
        }
    }
    stack[start_idx..].reverse();
}

fn flush_inline_block(inline_acc: &mut String, text_blocks: &mut Vec<String>) {
    let norm = normalize_plain_text(inline_acc);
    inline_acc.clear();
    if !norm.is_empty() {
        for part in norm.split("\n\n") {
            let trimmed = part.trim();
            if !trimmed.is_empty() {
                text_blocks.push(trimmed.to_string());
            }
        }
    }
}

fn is_book_block_tag(tag: &str) -> bool {
    matches!(
        tag,
        "p" | "div"
            | "section"
            | "article"
            | "main"
            | "aside"
            | "header"
            | "footer"
            | "nav"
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
            | "figure"
            | "figcaption"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
    )
}

fn map_allowed_book_tag(tag: &str) -> Option<&'static str> {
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
        "dl" => Some("dl"),
        "dt" => Some("dt"),
        "dd" => Some("dd"),
        "table" => Some("table"),
        "thead" => Some("thead"),
        "tbody" | "tfoot" => Some("tbody"),
        "tr" => Some("tr"),
        "th" => Some("th"),
        "td" => Some("td"),
        "figure" => Some("figure"),
        "figcaption" => Some("figcaption"),
        "strong" | "b" => Some("strong"),
        "em" | "i" | "cite" | "dfn" => Some("em"),
        "u" => Some("u"),
        "del" | "s" | "strike" => Some("del"),
        "mark" => Some("mark"),
        "small" => Some("small"),
        "sup" => Some("sup"),
        "sub" => Some("sub"),
        "a" => Some("a"),
        "aside" => Some("aside"),
        "section" => Some("section"),
        "div" | "article" | "main" | "header" | "footer" | "nav" => Some("div"),
        _ => None,
    }
}

fn sanitize_anchor_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_ANCHOR_ID_LEN {
        return None;
    }
    if trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        Some(trimmed.to_string())
    } else {
        None
    }
}

fn canonical_raster_mime(raw: &str) -> Option<&'static str> {
    let base = raw.split(';').next()?.trim().to_ascii_lowercase();
    match base.as_str() {
        "image/png" => Some("image/png"),
        "image/jpeg" | "image/jpg" => Some("image/jpeg"),
        "image/gif" => Some("image/gif"),
        "image/webp" => Some("image/webp"),
        "image/bmp" => Some("image/bmp"),
        _ => None,
    }
}

fn resolve_chapter_img_src(raw_src: &str, ctx: &mut SanitizeContext<'_>) -> Option<String> {
    let trimmed = raw_src.trim();
    if trimmed.is_empty()
        || trimmed
            .bytes()
            .any(|b| b < 0x20 && !b.is_ascii_whitespace())
    {
        return None;
    }

    if starts_with_ascii_ci(trimmed.as_bytes(), b"data:") {
        if trimmed.len() > MAX_IMAGE_ENTRY_BYTES {
            return None;
        }
        let comma_pos = trimmed.find(',')?;
        let header = trimmed[5..comma_pos].trim().to_ascii_lowercase();
        let mime_part = header.strip_suffix(";base64")?;
        let clean_mime = canonical_raster_mime(mime_part)?;
        let compact_b64: String = trimmed[comma_pos + 1..]
            .chars()
            .filter(|c| !c.is_ascii_whitespace())
            .collect();
        let decoded = BASE64_STANDARD.decode(compact_b64.as_bytes()).ok()?;
        if decoded.is_empty() || decoded.len() > MAX_IMAGE_ENTRY_BYTES {
            return None;
        }
        if ctx.image_bytes_used.saturating_add(decoded.len()) > MAX_CHAPTER_IMAGES_TOTAL_BYTES {
            return None;
        }
        ctx.image_bytes_used = ctx.image_bytes_used.saturating_add(decoded.len());
        let canonical = BASE64_STANDARD.encode(&decoded);
        return Some(format!("data:{clean_mime};base64,{canonical}"));
    }

    // Never allow external HTTP(S), protocol-relative, script, or root-relative `/...` images.
    if trimmed.starts_with('/') || has_url_scheme(trimmed) {
        return None;
    }

    let images = ctx.inline_images?;
    let resolved = resolve_archive_relative_path(ctx.current_href, trimmed)?;
    let (mime, raw_bytes) = images.get(&resolved)?;
    let clean_mime = canonical_raster_mime(mime)?;
    if raw_bytes.is_empty() || raw_bytes.len() > MAX_IMAGE_ENTRY_BYTES {
        return None;
    }
    if ctx.image_bytes_used.saturating_add(raw_bytes.len()) > MAX_CHAPTER_IMAGES_TOTAL_BYTES {
        return None;
    }
    ctx.image_bytes_used = ctx.image_bytes_used.saturating_add(raw_bytes.len());
    let encoded = BASE64_STANDARD.encode(raw_bytes);
    Some(format!("data:{clean_mime};base64,{encoded}"))
}

enum SanitizedLink {
    Fragment(String),
    InternalChapter { href: String, chapter_index: u32 },
    External(String),
}

fn sanitize_chapter_link(
    raw_href: &str,
    current_href: Option<&str>,
    chapter_href_map: Option<&HashMap<String, u32>>,
) -> Option<SanitizedLink> {
    let trimmed = raw_href.trim();
    if trimmed.is_empty() || trimmed.bytes().any(|b| b < 0x20 || b == 0x7F) {
        return None;
    }
    if let Some(frag_body) = trimmed.strip_prefix('#') {
        if frag_body.is_empty() {
            return Some(SanitizedLink::Fragment("#".to_string()));
        }
        let clean_frag = sanitize_anchor_id(frag_body)?;
        return Some(SanitizedLink::Fragment(format!("#{clean_frag}")));
    }

    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("javascript:")
        || lower.starts_with("data:")
        || lower.starts_with("vbscript:")
        || lower.starts_with("file:")
        || lower.starts_with("blob:")
        || lower.starts_with("//")
    {
        return None;
    }
    if lower.starts_with("mailto:") {
        return Some(SanitizedLink::External(trimmed.to_string()));
    }
    if let Ok(parsed) = Url::parse(trimmed) {
        if matches!(parsed.scheme(), "http" | "https") {
            return Some(SanitizedLink::External(parsed.to_string()));
        }
        return None;
    }

    // Relative non-book root paths (`/api/v1/...`) are always stripped.
    if trimmed.starts_with('/') {
        return None;
    }

    let href_map = chapter_href_map?;
    let (path_part, frag_part) = match trimmed.split_once('#') {
        Some((p, f)) => (p, Some(f)),
        None => (trimmed, None),
    };
    let resolved = resolve_archive_relative_path(current_href, path_part)?;
    let &target_idx = href_map.get(&resolved)?;
    let rewritten_href = frag_part
        .and_then(sanitize_anchor_id)
        .map_or_else(|| format!("#lumi-ch-{target_idx}"), |id| format!("#{id}"));
    Some(SanitizedLink::InternalChapter {
        href: rewritten_href,
        chapter_index: target_idx,
    })
}

fn has_url_scheme(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.is_empty() || !bytes[0].is_ascii_alphabetic() {
        return false;
    }
    for &b in &bytes[1..] {
        if b == b':' {
            return true;
        }
        if !(b.is_ascii_alphanumeric() || b == b'+' || b == b'-' || b == b'.') {
            return false;
        }
    }
    false
}

fn contains_ascii_ci(haystack: &[u8], needle_lower: &[u8]) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    haystack.windows(needle_lower.len()).any(|w| {
        w.iter()
            .zip(needle_lower.iter())
            .all(|(h, n)| h.to_ascii_lowercase() == *n)
    })
}

fn plain_text_to_paragraphs_html(plain_text: &str) -> String {
    plain_text
        .split("\n\n")
        .filter(|b| !b.trim().is_empty())
        .map(|b| format!("<p>{}</p>", escape_html_text(b.trim())))
        .collect::<Vec<_>>()
        .join("")
}

fn escape_html_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            other => out.push(other),
        }
    }
    out
}

fn escape_html_attr(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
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

fn make_chapter_key(prefix: &str, body: &str) -> String {
    let candidate = format!("{prefix}:{body}");
    if candidate.len() <= MAX_CHAPTER_KEY_LEN {
        candidate
    } else {
        let mut hasher = Sha256::new();
        hasher.update(candidate.as_bytes());
        format!("{prefix}:sha256:{}", hex::encode(hasher.finalize()))
    }
}

// ==================== EPUB 2 & EPUB 3 PARSER (H8, H9, M9) ====================

struct ZipBudget {
    archive_compressed_len: u64,
    total_uncompressed: u64,
    total_entry_compressed: u64,
}

impl ZipBudget {
    fn new(archive_compressed_len: usize) -> Self {
        Self {
            archive_compressed_len: archive_compressed_len as u64,
            total_uncompressed: 0,
            total_entry_compressed: 0,
        }
    }

    fn read_entry(
        &mut self,
        archive: &mut ZipArchive<Cursor<&[u8]>>,
        entry_idx: usize,
        max_entry_bytes: usize,
    ) -> LumiResult<Vec<u8>> {
        let file = archive
            .by_index(entry_idx)
            .map_err(|err| parse_failed(format!("Failed to read EPUB ZIP entry: {err}")))?;
        let entry_compressed = file.compressed_size();
        let remaining_total = (MAX_ARCHIVE_BYTES as u64).saturating_sub(self.total_uncompressed);
        let cap = (max_entry_bytes as u64).min(remaining_total);

        let mut buf = Vec::new();
        file.take(cap.saturating_add(1))
            .read_to_end(&mut buf)
            .map_err(|err| parse_failed(format!("Failed to decompress EPUB ZIP entry: {err}")))?;

        if buf.len() as u64 > cap {
            return Err(quota_exceeded(
                "EPUB entry exceeds maximum allowed uncompressed size",
            ));
        }

        let entry_uncompressed = buf.len() as u64;
        if entry_uncompressed > ZIP_RATIO_GRACE_BYTES
            && entry_uncompressed
                > entry_compressed
                    .max(1)
                    .saturating_mul(MAX_ZIP_INFLATION_RATIO)
        {
            return Err(quota_exceeded(
                "EPUB entry decompression ratio exceeds 100:1 limit",
            ));
        }

        self.total_uncompressed = self.total_uncompressed.saturating_add(entry_uncompressed);
        self.total_entry_compressed = self.total_entry_compressed.saturating_add(entry_compressed);

        if self.total_uncompressed > MAX_ARCHIVE_BYTES as u64 {
            return Err(quota_exceeded(
                "EPUB cumulative uncompressed content exceeds 200 MiB limit",
            ));
        }
        if self.total_uncompressed > ZIP_RATIO_GRACE_BYTES
            && (self.total_uncompressed
                > self
                    .total_entry_compressed
                    .max(1)
                    .saturating_mul(MAX_ZIP_INFLATION_RATIO)
                || self.total_uncompressed
                    > self
                        .archive_compressed_len
                        .max(1)
                        .saturating_mul(MAX_ZIP_INFLATION_RATIO))
        {
            return Err(quota_exceeded(
                "EPUB cumulative decompression ratio exceeds 100:1 limit",
            ));
        }

        Ok(buf)
    }
}

struct ManifestItem {
    id: String,
    resolved_href: String,
    media_type: String,
}

struct SpineEntry {
    idref: String,
    is_nonlinear: bool,
}

#[derive(Default)]
struct OpfPackage {
    title: Option<String>,
    creators: Vec<String>,
    language: Option<String>,
    publisher: Option<String>,
    description: Option<String>,
    isbn: Option<String>,
    manifest: HashMap<String, ManifestItem>,
    nav_href: Option<String>,
    ncx_by_mime_href: Option<String>,
    spine_toc_id: Option<String>,
    spine: Vec<SpineEntry>,
}

/// Scans raw ZIP Central Directory headers (`PK\x01\x02`) before `zip::ZipArchive` builds its
/// internal `IndexMap` (which would otherwise silently overwrite duplicate entry names and allow
/// parser-differential shadowing attacks).
fn reject_raw_zip_central_dir_duplicates(bytes: &[u8]) -> LumiResult<()> {
    if bytes.len() < 22 {
        return Ok(());
    }
    let min_eocd = bytes.len().saturating_sub(22 + 65_535);
    let mut eocd_pos: Option<usize> = None;
    for pos in (min_eocd..=bytes.len() - 22).rev() {
        if &bytes[pos..pos + 4] == b"PK\x05\x06" {
            let comment_len = u16::from_le_bytes([bytes[pos + 20], bytes[pos + 21]]) as usize;
            if pos + 22 + comment_len == bytes.len() {
                eocd_pos = Some(pos);
                break;
            }
        }
    }
    let Some(eocd) = eocd_pos else {
        return Ok(());
    };
    let cd_size = u32::from_le_bytes([
        bytes[eocd + 12],
        bytes[eocd + 13],
        bytes[eocd + 14],
        bytes[eocd + 15],
    ]) as usize;
    let cd_offset = u32::from_le_bytes([
        bytes[eocd + 16],
        bytes[eocd + 17],
        bytes[eocd + 18],
        bytes[eocd + 19],
    ]) as usize;
    let Some(cd_end) = cd_offset.checked_add(cd_size) else {
        return Ok(());
    };
    if cd_end > eocd {
        return Ok(());
    }

    let mut seen_exact: HashSet<String> = HashSet::new();
    let mut seen_lower: HashSet<String> = HashSet::new();
    let mut cur = cd_offset;
    let mut count = 0usize;
    while cur + 46 <= cd_end {
        if &bytes[cur..cur + 4] != b"PK\x01\x02" {
            break;
        }
        count += 1;
        if count > MAX_ZIP_ENTRIES {
            return Err(quota_exceeded(format!(
                "EPUB archive entry count exceeds limit ({MAX_ZIP_ENTRIES})"
            )));
        }
        let name_len = u16::from_le_bytes([bytes[cur + 28], bytes[cur + 29]]) as usize;
        let extra_len = u16::from_le_bytes([bytes[cur + 30], bytes[cur + 31]]) as usize;
        let comment_len = u16::from_le_bytes([bytes[cur + 32], bytes[cur + 33]]) as usize;
        let Some(name_end) = (cur + 46).checked_add(name_len) else {
            break;
        };
        if name_end > cd_end {
            break;
        }
        let raw_name = std::str::from_utf8(&bytes[cur + 46..name_end])
            .map_err(|_| parse_failed("EPUB archive contains non-UTF-8 entry path"))?;
        let is_dir = raw_name.ends_with('/');
        let norm_path = validate_and_normalize_zip_path(raw_name, is_dir)?;
        if !is_dir {
            if !seen_exact.insert(norm_path.clone()) {
                return Err(parse_failed(format!(
                    "EPUB archive contains duplicate entry path: {norm_path}"
                )));
            }
            if !seen_lower.insert(norm_path.to_ascii_lowercase()) {
                return Err(parse_failed(format!(
                    "EPUB archive contains ASCII-case-colliding entry path: {norm_path}"
                )));
            }
        }
        let Some(next) = name_end
            .checked_add(extra_len)
            .and_then(|v| v.checked_add(comment_len))
        else {
            break;
        };
        cur = next;
    }
    Ok(())
}

/// Parses an EPUB 2 or EPUB 3 archive with strict ZIP-bomb, symlink, path-traversal,
/// duplicate/case-collision, XML XXE/DTD, and HTML subresource guards.
pub fn parse_epub(bytes: &[u8], fallback_title: Option<&str>) -> LumiResult<ParsedLibraryBook> {
    if bytes.is_empty() {
        return Err(parse_failed("EPUB archive is empty"));
    }
    if bytes.len() > MAX_ARCHIVE_BYTES {
        return Err(quota_exceeded("EPUB archive exceeds 200 MiB limit"));
    }
    reject_raw_zip_central_dir_duplicates(bytes)?;

    let mut archive = ZipArchive::new(Cursor::new(bytes))
        .map_err(|err| parse_failed(format!("Invalid EPUB ZIP archive: {err}")))?;
    if archive.is_empty() {
        return Err(parse_failed("EPUB archive contains no entries"));
    }
    if archive.len() > MAX_ZIP_ENTRIES {
        return Err(quota_exceeded(format!(
            "EPUB archive entry count exceeds limit ({MAX_ZIP_ENTRIES})"
        )));
    }

    // Gate 1 M9: First pass validates paths, symlinks, duplicates, ASCII case collisions,
    // and declared compression ratios across ALL archive entries before extracting anything.
    let mut seen_exact: HashSet<String> = HashSet::with_capacity(archive.len());
    let mut seen_lower: HashSet<String> = HashSet::with_capacity(archive.len());
    let mut entry_index_by_path: HashMap<String, usize> = HashMap::with_capacity(archive.len());
    let mut entry_path_by_lower: HashMap<String, String> = HashMap::with_capacity(archive.len());
    let mut entry_declared_size: HashMap<usize, u64> = HashMap::with_capacity(archive.len());
    let mut declared_total_uncompressed = 0u64;
    let mut declared_total_compressed = 0u64;

    for idx in 0..archive.len() {
        let file = archive
            .by_index(idx)
            .map_err(|err| parse_failed(format!("Invalid EPUB ZIP entry header: {err}")))?;
        if let Some(mode) = file.unix_mode() {
            if (mode & 0o170_000) == 0o120_000 {
                return Err(parse_failed(
                    "EPUB archive contains forbidden symlink entry",
                ));
            }
        }

        let is_dir = file.is_dir() || file.name().ends_with('/');
        let norm_path = validate_and_normalize_zip_path(file.name(), is_dir)?;
        if is_dir {
            continue;
        }

        if !seen_exact.insert(norm_path.clone()) {
            return Err(parse_failed(format!(
                "EPUB archive contains duplicate entry path: {norm_path}"
            )));
        }
        let lower = norm_path.to_ascii_lowercase();
        if !seen_lower.insert(lower.clone()) {
            return Err(parse_failed(format!(
                "EPUB archive contains ASCII-case-colliding entry path: {norm_path}"
            )));
        }

        let declared_size = file.size();
        let declared_comp = file.compressed_size();
        if declared_size > MAX_ARCHIVE_BYTES as u64 {
            return Err(quota_exceeded(
                "EPUB entry declared size exceeds 200 MiB limit",
            ));
        }
        if declared_size > ZIP_RATIO_GRACE_BYTES
            && declared_size > declared_comp.max(1).saturating_mul(MAX_ZIP_INFLATION_RATIO)
        {
            return Err(quota_exceeded(
                "EPUB entry declared decompression ratio exceeds 100:1 limit",
            ));
        }
        declared_total_uncompressed = declared_total_uncompressed.saturating_add(declared_size);
        declared_total_compressed = declared_total_compressed.saturating_add(declared_comp);
        if declared_total_uncompressed > MAX_ARCHIVE_BYTES as u64 {
            return Err(quota_exceeded(
                "EPUB archive declared uncompressed size exceeds 200 MiB limit",
            ));
        }

        entry_index_by_path.insert(norm_path.clone(), idx);
        entry_path_by_lower.insert(lower, norm_path);
        entry_declared_size.insert(idx, declared_size);
    }

    if declared_total_uncompressed > ZIP_RATIO_GRACE_BYTES
        && declared_total_uncompressed
            > declared_total_compressed
                .max(1)
                .saturating_mul(MAX_ZIP_INFLATION_RATIO)
    {
        return Err(quota_exceeded(
            "EPUB archive declared cumulative decompression ratio exceeds 100:1 limit",
        ));
    }

    let mut budget = ZipBudget::new(bytes.len());

    // 1. Locate OPF package via META-INF/container.xml.
    let container_idx = lookup_zip_entry(
        &entry_index_by_path,
        &entry_path_by_lower,
        "META-INF/container.xml",
    )
    .ok_or_else(|| parse_failed("EPUB is missing META-INF/container.xml"))?;
    let container_bytes =
        budget.read_entry(&mut archive, container_idx, MAX_XML_OR_HTML_ENTRY_BYTES)?;
    let container_xml = decode_text_bytes(&container_bytes);
    reject_dangerous_xml_dtd(&container_xml)?;
    let opf_raw_path = parse_container_xml(&normalize_xhtml_named_entities(&container_xml))?;
    let opf_path = validate_and_normalize_zip_path(&opf_raw_path, false)?;

    // 2. Parse OPF metadata, manifest, and spine.
    let opf_idx = lookup_zip_entry(&entry_index_by_path, &entry_path_by_lower, &opf_path)
        .ok_or_else(|| parse_failed(format!("EPUB OPF package not found: {opf_path}")))?;
    let opf_bytes = budget.read_entry(&mut archive, opf_idx, MAX_XML_OR_HTML_ENTRY_BYTES)?;
    let opf_xml = decode_text_bytes(&opf_bytes);
    reject_dangerous_xml_dtd(&opf_xml)?;
    let opf = parse_opf_package(&normalize_xhtml_named_entities(&opf_xml), &opf_path)?;

    if opf.spine.len() > MAX_CHAPTERS_PER_BOOK {
        return Err(quota_exceeded(format!(
            "EPUB spine exceeds maximum chapter limit ({MAX_CHAPTERS_PER_BOOK})"
        )));
    }

    // 3. Partition spine: linear items first (0..L), nonlinear items after (L..L+N).
    let mut linear_items: Vec<(&ManifestItem, usize, bool)> = Vec::new();
    let mut nonlinear_items: Vec<(&ManifestItem, usize, bool)> = Vec::new();
    for entry in &opf.spine {
        let Some(item) = opf.manifest.get(&entry.idref) else {
            continue;
        };
        let Some(zip_idx) = lookup_zip_entry(
            &entry_index_by_path,
            &entry_path_by_lower,
            &item.resolved_href,
        ) else {
            continue;
        };
        if entry.is_nonlinear {
            nonlinear_items.push((item, zip_idx, true));
        } else {
            linear_items.push((item, zip_idx, false));
        }
    }

    if linear_items.is_empty() && !nonlinear_items.is_empty() {
        for (_, _, is_nl) in &mut nonlinear_items {
            *is_nl = false;
        }
        linear_items = nonlinear_items;
        nonlinear_items = Vec::new();
    }

    let mut ordered_spine = Vec::with_capacity(linear_items.len() + nonlinear_items.len());
    ordered_spine.extend(linear_items);
    ordered_spine.extend(nonlinear_items);

    if ordered_spine.is_empty() {
        return Err(parse_failed("EPUB contains no readable spine chapters"));
    }

    let mut chapter_href_map: HashMap<String, u32> = HashMap::with_capacity(ordered_spine.len());
    for (idx, (item, _, _)) in ordered_spine.iter().enumerate() {
        chapter_href_map
            .entry(item.resolved_href.clone())
            .or_insert(idx as u32);
    }

    // 4. Cache small internal raster images (<= 256 KiB each, up to 32 MiB book budget)
    // in deterministic sorted path order.
    let mut inline_images: HashMap<String, (String, Vec<u8>)> = HashMap::new();
    let mut cached_img_bytes = 0usize;
    let mut candidate_images: Vec<(String, &'static str, usize)> = Vec::new();
    let mut manifest_raster_paths: HashSet<String> = HashSet::new();
    for item in opf.manifest.values() {
        let Some(clean_mime) = canonical_raster_mime(&item.media_type) else {
            continue;
        };
        let Some(zip_idx) = lookup_zip_entry(
            &entry_index_by_path,
            &entry_path_by_lower,
            &item.resolved_href,
        ) else {
            continue;
        };
        if manifest_raster_paths.insert(item.resolved_href.clone()) {
            candidate_images.push((item.resolved_href.clone(), clean_mime, zip_idx));
        }
    }
    for (path, &zip_idx) in &entry_index_by_path {
        if manifest_raster_paths.contains(path) {
            continue;
        }
        if let Some(clean_mime) = guess_raster_mime_from_path(path) {
            candidate_images.push((path.clone(), clean_mime, zip_idx));
        }
    }
    candidate_images.sort_by(|a, b| a.0.cmp(&b.0));

    for (path, clean_mime, zip_idx) in candidate_images {
        if cached_img_bytes >= MAX_BOOK_CACHED_IMAGES_BYTES {
            break;
        }
        let declared = entry_declared_size.get(&zip_idx).copied().unwrap_or(0);
        if declared > MAX_IMAGE_ENTRY_BYTES as u64 {
            continue;
        }
        let img_bytes = budget.read_entry(&mut archive, zip_idx, MAX_IMAGE_ENTRY_BYTES)?;
        if !img_bytes.is_empty() && img_bytes.len() <= MAX_IMAGE_ENTRY_BYTES {
            cached_img_bytes = cached_img_bytes.saturating_add(img_bytes.len());
            inline_images.insert(path, (clean_mime.to_string(), img_bytes));
        }
    }

    // 5. Parse and sanitize every spine chapter.
    let mut raw_cache: HashMap<usize, String> = HashMap::new();
    let mut chapters: Vec<ParsedChapter> = Vec::with_capacity(ordered_spine.len());
    for (idx, (item, zip_idx, is_nonlinear)) in ordered_spine.iter().enumerate() {
        let chapter_index = idx as u32;
        let normalized_html = if let Some(cached) = raw_cache.get(zip_idx) {
            cached.clone()
        } else {
            let entry_bytes =
                budget.read_entry(&mut archive, *zip_idx, MAX_XML_OR_HTML_ENTRY_BYTES)?;
            let raw_str = decode_text_bytes(&entry_bytes);
            reject_dangerous_xml_dtd(&raw_str)?;
            let norm = normalize_xhtml_named_entities(&raw_str);
            raw_cache.insert(*zip_idx, norm.clone());
            norm
        };

        let inferred_title = extract_xhtml_heading_title(&normalized_html).unwrap_or_default();
        let sanitized = sanitize_book_chapter_html(
            &normalized_html,
            chapter_index,
            Some(&item.resolved_href),
            Some(&chapter_href_map),
            Some(&inline_images),
        );
        let content_sha256 = chapter_content_sha256(&sanitized.plain_text);
        let chapter_key = make_chapter_key("epub", &format!("{}:{}", item.id, item.resolved_href));

        chapters.push(ParsedChapter {
            chapter_index,
            title: inferred_title,
            content_html: sanitized.content_html,
            plain_text: sanitized.plain_text,
            content_sha256,
            is_nonlinear: *is_nonlinear,
            source_href: Some(item.resolved_href.clone()),
            chapter_key,
            coordinates: sanitized.coordinates,
        });
    }

    // 6. Parse TOC from EPUB 3 Nav first, falling back to EPUB 2 NCX, then chapter titles.
    let mut toc: Vec<TocEntry> = Vec::new();
    if let Some(ref nav_href) = opf.nav_href {
        if let Some(nav_idx) =
            lookup_zip_entry(&entry_index_by_path, &entry_path_by_lower, nav_href)
        {
            let nav_str = if let Some(cached) = raw_cache.get(&nav_idx) {
                cached.clone()
            } else {
                let nav_bytes =
                    budget.read_entry(&mut archive, nav_idx, MAX_XML_OR_HTML_ENTRY_BYTES)?;
                let raw_nav = decode_text_bytes(&nav_bytes);
                reject_dangerous_xml_dtd(&raw_nav)?;
                normalize_xhtml_named_entities(&raw_nav)
            };
            toc = parse_epub3_nav_toc(&nav_str, nav_href, &chapter_href_map);
        }
    }

    if toc.is_empty() {
        let ncx_href = opf
            .spine_toc_id
            .as_deref()
            .and_then(|id| opf.manifest.get(id))
            .map(|item| item.resolved_href.as_str())
            .or(opf.ncx_by_mime_href.as_deref());
        if let Some(ncx_path) = ncx_href {
            if let Some(ncx_idx) =
                lookup_zip_entry(&entry_index_by_path, &entry_path_by_lower, ncx_path)
            {
                let ncx_bytes =
                    budget.read_entry(&mut archive, ncx_idx, MAX_XML_OR_HTML_ENTRY_BYTES)?;
                let raw_ncx = decode_text_bytes(&ncx_bytes);
                reject_dangerous_xml_dtd(&raw_ncx)?;
                let norm_ncx = normalize_xhtml_named_entities(&raw_ncx);
                toc = parse_epub2_ncx_toc(&norm_ncx, ncx_path, &chapter_href_map)?;
            }
        }
    }

    // Backfill empty chapter titles from TOC labels or deterministic numbering.
    let mut toc_title_by_chapter: HashMap<u32, String> = HashMap::new();
    for entry in &toc {
        toc_title_by_chapter
            .entry(entry.chapter_index)
            .or_insert_with(|| entry.title.clone());
    }
    for ch in &mut chapters {
        if ch.title.trim().is_empty() {
            if let Some(toc_title) = toc_title_by_chapter.get(&ch.chapter_index) {
                ch.title = toc_title.clone();
            } else if ch.is_nonlinear {
                ch.title = format!("Note {}", ch.chapter_index + 1);
            } else {
                ch.title = format!("Chapter {}", ch.chapter_index + 1);
            }
        }
    }

    if toc.is_empty() {
        for ch in chapters
            .iter()
            .filter(|c| !c.is_nonlinear)
            .take(MAX_TOC_ENTRIES)
        {
            toc.push(TocEntry {
                title: ch.title.clone(),
                chapter_index: ch.chapter_index,
                block_index: None,
                level: 1,
                href: ch.source_href.clone(),
            });
        }
    }
    if toc.len() > MAX_TOC_ENTRIES {
        toc.truncate(MAX_TOC_ENTRIES);
    }

    let title = opf
        .title
        .filter(|t| !t.trim().is_empty())
        .or_else(|| {
            fallback_title
                .map(normalize_plain_text)
                .filter(|t| !t.is_empty())
        })
        .or_else(|| {
            chapters
                .first()
                .map(|c| c.title.clone())
                .filter(|t| !t.is_empty())
        })
        .unwrap_or_else(|| "Untitled EPUB".to_string());

    let author = if opf.creators.is_empty() {
        None
    } else {
        Some(opf.creators.join(", "))
    };

    let summary = opf
        .description
        .filter(|d| !d.trim().is_empty())
        .map(|d| make_excerpt(&d, 300))
        .or_else(|| {
            chapters
                .iter()
                .find(|c| !c.is_nonlinear && !c.plain_text.is_empty())
                .map(|c| make_excerpt(&c.plain_text, 280))
        })
        .unwrap_or_default();

    Ok(ParsedLibraryBook {
        format: LibraryFormat::Epub,
        title,
        author,
        summary,
        language: opf.language,
        isbn: opf.isbn,
        publisher: opf.publisher,
        toc,
        chapters,
        stripped_dangerous_actions: 0,
    })
}

fn lookup_zip_entry(
    exact: &HashMap<String, usize>,
    lower_to_exact: &HashMap<String, String>,
    path: &str,
) -> Option<usize> {
    if let Some(&idx) = exact.get(path) {
        return Some(idx);
    }
    let key = lower_to_exact.get(&path.to_ascii_lowercase())?;
    exact.get(key).copied()
}

fn validate_and_normalize_zip_path(raw: &str, is_dir: bool) -> LumiResult<String> {
    if raw.is_empty() {
        return Err(parse_failed("ZIP archive contains empty entry path"));
    }
    if raw.contains('\0') {
        return Err(parse_failed("ZIP archive entry path contains NUL byte"));
    }
    if raw.contains('\\') {
        return Err(parse_failed(
            "ZIP archive entry path contains forbidden backslash",
        ));
    }
    if raw.starts_with('/') {
        return Err(parse_failed(
            "ZIP archive entry path contains forbidden leading slash",
        ));
    }
    let bytes = raw.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(parse_failed(
            "ZIP archive entry path contains forbidden drive prefix",
        ));
    }

    let trimmed = if is_dir {
        raw.trim_end_matches('/')
    } else {
        raw
    };
    if trimmed.is_empty() {
        return if is_dir {
            Ok(String::new())
        } else {
            Err(parse_failed("ZIP archive entry path is empty"))
        };
    }

    let mut segments: Vec<&str> = Vec::new();
    for seg in trimmed.split('/') {
        if seg == ".." {
            return Err(parse_failed(
                "ZIP archive entry path contains forbidden traversal segment (..)",
            ));
        }
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg.len() >= 2 && seg.as_bytes()[0].is_ascii_alphabetic() && seg.as_bytes()[1] == b':' {
            return Err(parse_failed(
                "ZIP archive entry path contains forbidden drive segment",
            ));
        }
        segments.push(seg);
    }

    if segments.is_empty() && !is_dir {
        return Err(parse_failed("ZIP archive entry path resolves to empty"));
    }
    Ok(segments.join("/"))
}

fn resolve_archive_relative_path(base_href: Option<&str>, raw_href: &str) -> Option<String> {
    let without_frag = raw_href.split('#').next()?;
    let without_query = without_frag.split('?').next()?.trim();
    if without_query.is_empty() {
        return base_href.map(str::to_string);
    }
    if without_query.starts_with('/')
        || without_query.contains('\0')
        || without_query.contains('\\')
        || has_url_scheme(without_query)
    {
        return None;
    }

    let decoded = percent_decode_path(without_query)?;
    if decoded.starts_with('/')
        || decoded.contains('\0')
        || decoded.contains('\\')
        || (decoded.len() >= 2
            && decoded.as_bytes()[0].is_ascii_alphabetic()
            && decoded.as_bytes()[1] == b':')
    {
        return None;
    }

    let mut segments: Vec<&str> = Vec::new();
    if let Some(base) = base_href {
        if let Some((dir, _)) = base.rsplit_once('/') {
            for seg in dir.split('/') {
                if !seg.is_empty() && seg != "." {
                    segments.push(seg);
                }
            }
        }
    }

    for seg in decoded.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                segments.pop()?;
            }
            normal => segments.push(normal),
        }
    }

    if segments.is_empty() {
        None
    } else {
        Some(segments.join("/"))
    }
}

fn percent_decode_path(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2])) {
                let decoded = (hi << 4) | lo;
                if decoded == 0 || decoded == b'\\' {
                    return None;
                }
                out.push(decoded);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).ok()
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn guess_raster_mime_from_path(path: &str) -> Option<&'static str> {
    let ext = path.rsplit('.').next()?.to_ascii_lowercase();
    match ext.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "bmp" => Some("image/bmp"),
        _ => None,
    }
}

fn xml_local_name(raw: &[u8]) -> String {
    let start = raw.iter().position(|&b| b == b':').map_or(0, |idx| idx + 1);
    String::from_utf8_lossy(&raw[start..]).to_ascii_lowercase()
}

fn collect_xml_attrs(element: &BytesStart<'_>) -> LumiResult<Vec<(String, String)>> {
    let mut attrs = Vec::new();
    for attr in element.attributes() {
        let attr =
            attr.map_err(|err| parse_failed(format!("Invalid EPUB XML attribute: {err}")))?;
        let key = xml_local_name(attr.key.as_ref());
        let val = attr
            .unescape_value()
            .map_err(|err| parse_failed(format!("Invalid EPUB XML attribute value: {err}")))?
            .into_owned();
        attrs.push((key, val));
    }
    Ok(attrs)
}

fn xml_attr<'a>(attrs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

fn consume_xml_text(reader: &mut XmlReader<&[u8]>, buf: &mut Vec<u8>) -> LumiResult<String> {
    let mut out = String::new();
    let mut depth = 1usize;
    loop {
        buf.clear();
        match reader
            .read_event_into(buf)
            .map_err(|err| parse_failed(format!("EPUB XML parse error: {err}")))?
        {
            XmlEvent::Start(_) => {
                depth += 1;
                if depth > MAX_XML_DEPTH {
                    return Err(parse_failed("EPUB XML nesting depth exceeds limit"));
                }
            }
            XmlEvent::End(_) => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    break;
                }
            }
            XmlEvent::Text(text) => match text.unescape() {
                Ok(v) => out.push_str(&v),
                Err(_) => out.push_str(&String::from_utf8_lossy(text.as_ref())),
            },
            XmlEvent::CData(data) => out.push_str(&String::from_utf8_lossy(&data)),
            XmlEvent::Eof => return Err(parse_failed("Unexpected EOF inside EPUB XML element")),
            _ => {}
        }
    }
    Ok(out)
}

fn parse_container_xml(xml: &str) -> LumiResult<String> {
    let mut reader = XmlReader::from_str(xml);
    reader.config_mut().trim_text(false);
    reader.config_mut().expand_empty_elements = false;
    reader.config_mut().check_end_names = true;

    let mut buf = Vec::new();
    let mut depth = 0usize;
    let mut fallback: Option<String> = None;

    loop {
        buf.clear();
        match reader
            .read_event_into(&mut buf)
            .map_err(|err| parse_failed(format!("Invalid EPUB container.xml: {err}")))?
        {
            XmlEvent::Start(el) => {
                depth += 1;
                if depth > MAX_XML_DEPTH {
                    return Err(parse_failed("EPUB container.xml nesting exceeds limit"));
                }
                if let Some(found) = inspect_container_rootfile(&el, &mut fallback)? {
                    return Ok(found);
                }
            }
            XmlEvent::Empty(el) => {
                if let Some(found) = inspect_container_rootfile(&el, &mut fallback)? {
                    return Ok(found);
                }
            }
            XmlEvent::End(_) => {
                depth = depth.saturating_sub(1);
            }
            XmlEvent::Eof => break,
            _ => {}
        }
    }

    fallback.ok_or_else(|| parse_failed("EPUB container.xml missing rootfile full-path"))
}

fn inspect_container_rootfile(
    el: &BytesStart<'_>,
    fallback: &mut Option<String>,
) -> LumiResult<Option<String>> {
    if xml_local_name(el.name().as_ref()) != "rootfile" {
        return Ok(None);
    }
    let attrs = collect_xml_attrs(el)?;
    let Some(full_path) = xml_attr(&attrs, "full-path")
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(None);
    };
    let is_opf = xml_attr(&attrs, "media-type")
        .is_some_and(|m| m.eq_ignore_ascii_case("application/oebps-package+xml"));
    if is_opf {
        return Ok(Some(full_path.to_string()));
    }
    if fallback.is_none() {
        *fallback = Some(full_path.to_string());
    }
    Ok(None)
}

enum OwnedXmlStep {
    Start {
        local: String,
        attrs: Vec<(String, String)>,
    },
    Empty {
        local: String,
        attrs: Vec<(String, String)>,
    },
    End(String),
    Other,
    Eof,
}

fn read_owned_xml_step(
    reader: &mut XmlReader<&[u8]>,
    buf: &mut Vec<u8>,
    context: &str,
) -> LumiResult<OwnedXmlStep> {
    buf.clear();
    let event = reader
        .read_event_into(buf)
        .map_err(|err| parse_failed(format!("{context}: {err}")))?;
    match event {
        XmlEvent::Start(el) => Ok(OwnedXmlStep::Start {
            local: xml_local_name(el.name().as_ref()),
            attrs: collect_xml_attrs(&el)?,
        }),
        XmlEvent::Empty(el) => Ok(OwnedXmlStep::Empty {
            local: xml_local_name(el.name().as_ref()),
            attrs: collect_xml_attrs(&el)?,
        }),
        XmlEvent::End(el) => Ok(OwnedXmlStep::End(xml_local_name(el.name().as_ref()))),
        XmlEvent::Eof => Ok(OwnedXmlStep::Eof),
        _ => Ok(OwnedXmlStep::Other),
    }
}

fn parse_opf_package(xml: &str, opf_path: &str) -> LumiResult<OpfPackage> {
    let mut reader = XmlReader::from_str(xml);
    reader.config_mut().trim_text(false);
    reader.config_mut().expand_empty_elements = false;
    reader.config_mut().check_end_names = true;

    let mut buf = Vec::new();
    let mut pkg = OpfPackage::default();
    let mut depth = 0usize;
    let mut in_metadata = false;
    let mut in_manifest = false;
    let mut in_spine = false;

    loop {
        match read_owned_xml_step(&mut reader, &mut buf, "Invalid EPUB OPF package")? {
            OwnedXmlStep::Start { local, attrs } => {
                depth += 1;
                if depth > MAX_XML_DEPTH {
                    return Err(parse_failed("EPUB OPF XML nesting exceeds limit"));
                }
                match local.as_str() {
                    "metadata" => in_metadata = true,
                    "manifest" => in_manifest = true,
                    "spine" => {
                        in_spine = true;
                        if pkg.spine_toc_id.is_none() {
                            pkg.spine_toc_id = xml_attr(&attrs, "toc")
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string);
                        }
                    }
                    "item" if in_manifest => {
                        register_manifest_item(&mut pkg, &attrs, opf_path);
                    }
                    "itemref" if in_spine => {
                        register_spine_item(&mut pkg, &attrs);
                    }
                    "title" | "creator" | "language" | "publisher" | "description"
                    | "identifier"
                        if in_metadata =>
                    {
                        let raw_text = consume_xml_text(&mut reader, &mut buf)?;
                        depth = depth.saturating_sub(1);
                        let clean = normalize_plain_text(&raw_text);
                        if !clean.is_empty() {
                            match local.as_str() {
                                "title" if pkg.title.is_none() => pkg.title = Some(clean),
                                "creator" => {
                                    if !pkg.creators.contains(&clean) {
                                        pkg.creators.push(clean);
                                    }
                                }
                                "language" if pkg.language.is_none() => pkg.language = Some(clean),
                                "publisher" if pkg.publisher.is_none() => {
                                    pkg.publisher = Some(clean);
                                }
                                "description" if pkg.description.is_none() => {
                                    pkg.description = Some(clean);
                                }
                                "identifier" if pkg.isbn.is_none() => {
                                    let scheme = xml_attr(&attrs, "scheme");
                                    pkg.isbn = extract_isbn(scheme, &clean);
                                }
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                }
            }
            OwnedXmlStep::Empty { local, attrs } => {
                if in_manifest && local == "item" {
                    register_manifest_item(&mut pkg, &attrs, opf_path);
                } else if in_spine && local == "itemref" {
                    register_spine_item(&mut pkg, &attrs);
                }
            }
            OwnedXmlStep::End(local) => {
                depth = depth.saturating_sub(1);
                match local.as_str() {
                    "metadata" => in_metadata = false,
                    "manifest" => in_manifest = false,
                    "spine" => in_spine = false,
                    _ => {}
                }
            }
            OwnedXmlStep::Eof => break,
            OwnedXmlStep::Other => {}
        }
    }

    Ok(pkg)
}

fn register_manifest_item(pkg: &mut OpfPackage, attrs: &[(String, String)], opf_path: &str) {
    let Some(id) = xml_attr(attrs, "id")
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return;
    };
    let Some(href) = xml_attr(attrs, "href")
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return;
    };
    let Some(resolved_href) = resolve_archive_relative_path(Some(opf_path), href) else {
        return;
    };
    let media_type = xml_attr(attrs, "media-type")
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let properties = xml_attr(attrs, "properties").unwrap_or("");

    if pkg.nav_href.is_none()
        && properties
            .split_whitespace()
            .any(|p| p.eq_ignore_ascii_case("nav"))
    {
        pkg.nav_href = Some(resolved_href.clone());
    }
    if pkg.ncx_by_mime_href.is_none() && media_type == "application/x-dtbncx+xml" {
        pkg.ncx_by_mime_href = Some(resolved_href.clone());
    }

    pkg.manifest.insert(
        id.to_string(),
        ManifestItem {
            id: id.to_string(),
            resolved_href,
            media_type,
        },
    );
}

fn register_spine_item(pkg: &mut OpfPackage, attrs: &[(String, String)]) {
    let Some(idref) = xml_attr(attrs, "idref")
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return;
    };
    let is_nonlinear =
        xml_attr(attrs, "linear").is_some_and(|v| v.trim().eq_ignore_ascii_case("no"));
    pkg.spine.push(SpineEntry {
        idref: idref.to_string(),
        is_nonlinear,
    });
}

fn extract_isbn(scheme: Option<&str>, raw_val: &str) -> Option<String> {
    let trimmed = raw_val.trim();
    let stripped = if starts_with_ascii_ci(trimmed.as_bytes(), b"urn:isbn:") {
        trimmed[9..].trim()
    } else {
        trimmed
    };
    let explicit_isbn = scheme.is_some_and(|s| s.to_ascii_lowercase().contains("isbn"))
        || starts_with_ascii_ci(trimmed.as_bytes(), b"urn:isbn:");

    let compact: String = stripped
        .chars()
        .filter(|c| c.is_ascii_digit() || matches!(c, 'X' | 'x'))
        .collect();
    let looks_like_isbn13 = compact.len() == 13
        && compact.bytes().all(|b| b.is_ascii_digit())
        && (compact.starts_with("978") || compact.starts_with("979"));
    let looks_like_isbn10 = compact.len() == 10
        && compact[..9].bytes().all(|b| b.is_ascii_digit())
        && (compact.as_bytes()[9].is_ascii_digit() || matches!(compact.as_bytes()[9], b'X' | b'x'));

    if (explicit_isbn && !stripped.is_empty()) || looks_like_isbn13 || looks_like_isbn10 {
        Some(stripped.to_string())
    } else {
        None
    }
}

fn extract_xhtml_heading_title(raw_html: &str) -> Option<String> {
    let doc = Html::parse_document(raw_html);
    for sel_str in ["body h1", "body h2", "body h3", "h1", "h2", "title"] {
        let Ok(sel) = Selector::parse(sel_str) else {
            continue;
        };
        if let Some(el) = doc.select(&sel).next() {
            let text = collect_element_text_bounded(el);
            let clean = normalize_plain_text(&text);
            if !clean.is_empty() && clean.chars().count() <= 200 {
                return Some(clean);
            }
        }
    }
    None
}

enum TextCollectOp<'a> {
    Text(&'a str),
    Element(ElementRef<'a>),
}

fn collect_element_text_bounded(root: ElementRef<'_>) -> String {
    let mut out = String::new();
    let mut ops: Vec<TextCollectOp<'_>> = vec![TextCollectOp::Element(root)];
    let mut visited = 0usize;

    while let Some(op) = ops.pop() {
        visited += 1;
        if visited > 1_024 || out.len() > 2_048 {
            break;
        }
        match op {
            TextCollectOp::Text(t) => out.push_str(t),
            TextCollectOp::Element(el) => {
                let name = el.value().name();
                if FORBIDDEN_BOOK_TAGS.contains(&name) && name != "title" {
                    continue;
                }
                let start = ops.len();
                for child in el.children() {
                    if let Node::Text(t) = child.value() {
                        ops.push(TextCollectOp::Text(t.as_ref()));
                    } else if let Some(ce) = ElementRef::wrap(child) {
                        ops.push(TextCollectOp::Element(ce));
                    }
                }
                ops[start..].reverse();
            }
        }
    }
    out
}

fn parse_epub3_nav_toc(
    nav_html: &str,
    nav_href: &str,
    chapter_href_map: &HashMap<String, u32>,
) -> Vec<TocEntry> {
    let doc = Html::parse_document(nav_html);
    let Ok(nav_sel) = Selector::parse("nav") else {
        return Vec::new();
    };

    let target_nav = doc
        .select(&nav_sel)
        .find(|nav| {
            nav.value().attrs().any(|(k, v)| {
                (k.eq_ignore_ascii_case("epub:type") || k.eq_ignore_ascii_case("type"))
                    && v.split_whitespace().any(|t| t.eq_ignore_ascii_case("toc"))
            }) || nav.value().attr("role").is_some_and(|r| {
                r.split_whitespace()
                    .any(|t| t.eq_ignore_ascii_case("doc-toc"))
            })
        })
        .or_else(|| doc.select(&nav_sel).next());

    let Some(nav_el) = target_nav else {
        return Vec::new();
    };

    let mut entries: Vec<TocEntry> = Vec::new();
    // Explicit heap stack: (element, current_ol_level, dom_depth).
    let mut stack: Vec<(ElementRef<'_>, u32, usize)> = vec![(nav_el, 0, 0)];
    let mut visited = 0usize;

    while let Some((el, level, depth)) = stack.pop() {
        visited += 1;
        if visited > MAX_DOM_NODES || entries.len() >= MAX_TOC_ENTRIES {
            break;
        }
        if depth > MAX_DOM_DEPTH {
            continue;
        }
        let tag = el.value().name();
        if FORBIDDEN_BOOK_TAGS.contains(&tag) {
            continue;
        }
        if tag == "a" {
            if let Some(raw_href) = el.value().attr("href").map(str::trim) {
                if let Some(resolved) = resolve_archive_relative_path(Some(nav_href), raw_href) {
                    if let Some(&chapter_index) = chapter_href_map.get(&resolved) {
                        let label = normalize_plain_text(&collect_element_text_bounded(el));
                        if !label.is_empty() {
                            let href_with_frag = match raw_href.split_once('#') {
                                Some((_, frag)) => sanitize_anchor_id(frag).map_or_else(
                                    || resolved.clone(),
                                    |id| format!("{resolved}#{id}"),
                                ),
                                None => resolved,
                            };
                            entries.push(TocEntry {
                                title: label,
                                chapter_index,
                                block_index: None,
                                level: level.max(1),
                                href: Some(href_with_frag),
                            });
                        }
                    }
                }
            }
            continue;
        }

        let next_level = if matches!(tag, "ol" | "ul") {
            level.saturating_add(1)
        } else {
            level
        };
        let start = stack.len();
        for child in el.children() {
            if let Some(ce) = ElementRef::wrap(child) {
                stack.push((ce, next_level, depth.saturating_add(1)));
            }
        }
        stack[start..].reverse();
    }

    entries
}

struct PendingNavPoint {
    level: u32,
    title: String,
    src: Option<String>,
}

fn parse_epub2_ncx_toc(
    ncx_xml: &str,
    ncx_href: &str,
    chapter_href_map: &HashMap<String, u32>,
) -> LumiResult<Vec<TocEntry>> {
    let mut reader = XmlReader::from_str(ncx_xml);
    reader.config_mut().trim_text(false);
    reader.config_mut().expand_empty_elements = false;
    reader.config_mut().check_end_names = true;

    let mut buf = Vec::new();
    let mut pending: Vec<PendingNavPoint> = Vec::new();
    let mut active_indices: Vec<usize> = Vec::new();
    let mut in_nav_map = false;
    let mut in_nav_label = false;
    let mut depth = 0usize;

    loop {
        match read_owned_xml_step(&mut reader, &mut buf, "Invalid EPUB NCX TOC")? {
            OwnedXmlStep::Start { local, attrs } => {
                depth += 1;
                if depth > MAX_XML_DEPTH {
                    return Err(parse_failed("EPUB NCX XML nesting exceeds limit"));
                }
                match local.as_str() {
                    "navmap" => in_nav_map = true,
                    "navpoint" if in_nav_map => {
                        if pending.len() < MAX_TOC_ENTRIES {
                            let idx = pending.len();
                            let level = (active_indices.len() as u32).saturating_add(1);
                            pending.push(PendingNavPoint {
                                level,
                                title: String::new(),
                                src: None,
                            });
                            active_indices.push(idx);
                        }
                    }
                    "navlabel" if !active_indices.is_empty() => in_nav_label = true,
                    "text" if in_nav_label => {
                        let raw_text = consume_xml_text(&mut reader, &mut buf)?;
                        depth = depth.saturating_sub(1);
                        let clean = normalize_plain_text(&raw_text);
                        if !clean.is_empty() {
                            if let Some(&cur) = active_indices.last() {
                                if pending[cur].title.is_empty() {
                                    pending[cur].title = clean;
                                }
                            }
                        }
                    }
                    "content" if !active_indices.is_empty() => {
                        if let Some(src) = xml_attr(&attrs, "src")
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            if let Some(&cur) = active_indices.last() {
                                if pending[cur].src.is_none() {
                                    pending[cur].src = Some(src.to_string());
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            OwnedXmlStep::Empty { local, attrs } => {
                if !active_indices.is_empty() && local == "content" {
                    if let Some(src) = xml_attr(&attrs, "src")
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        if let Some(&cur) = active_indices.last() {
                            if pending[cur].src.is_none() {
                                pending[cur].src = Some(src.to_string());
                            }
                        }
                    }
                }
            }
            OwnedXmlStep::End(local) => {
                depth = depth.saturating_sub(1);
                match local.as_str() {
                    "navmap" => in_nav_map = false,
                    "navpoint" => {
                        let _ = active_indices.pop();
                    }
                    "navlabel" => in_nav_label = false,
                    _ => {}
                }
            }
            OwnedXmlStep::Eof => break,
            OwnedXmlStep::Other => {}
        }
    }

    let mut toc = Vec::new();
    for item in pending {
        let Some(ref raw_src) = item.src else {
            continue;
        };
        if item.title.is_empty() {
            continue;
        }
        let Some(resolved) = resolve_archive_relative_path(Some(ncx_href), raw_src) else {
            continue;
        };
        let Some(&chapter_index) = chapter_href_map.get(&resolved) else {
            continue;
        };
        let href = match raw_src.split_once('#') {
            Some((_, frag)) => sanitize_anchor_id(frag)
                .map_or_else(|| resolved.clone(), |id| format!("{resolved}#{id}")),
            None => resolved,
        };
        toc.push(TocEntry {
            title: item.title,
            chapter_index,
            block_index: None,
            level: item.level,
            href: Some(href),
        });
    }
    Ok(toc)
}

// ==================== PDF PARSER & PRE-SCAN GUARD (H10) ====================

/// Linear `O(N)` lexical byte scanner rejecting PDF documents whose nesting depth of `[`/`]`,
/// `<<`/`>>`, and `(`/`)` exceeds `MAX_PDF_NESTING_DEPTH` (`64`), ignoring comments (`%...\n`),
/// non-paren bytes inside string literals, and `stream...endstream` binary payloads.
fn prescan_pdf_nesting_depth(bytes: &[u8]) -> LumiResult<()> {
    let len = bytes.len();
    let mut i = 0usize;
    let mut struct_depth = 0usize;
    let mut paren_depth = 0usize;

    while i < len {
        let b = bytes[i];
        if paren_depth > 0 {
            match b {
                b'\\' => {
                    i = i.saturating_add(2);
                    continue;
                }
                b'(' => {
                    paren_depth += 1;
                    if struct_depth.saturating_add(paren_depth) > MAX_PDF_NESTING_DEPTH {
                        return Err(parse_failed(
                            "PDF nesting depth exceeds maximum allowed limit (64)",
                        ));
                    }
                }
                b')' => {
                    paren_depth -= 1;
                }
                _ => {}
            }
            i += 1;
            continue;
        }

        match b {
            b'%' => {
                i += 1;
                while i < len && bytes[i] != b'\n' && bytes[i] != b'\r' {
                    i += 1;
                }
            }
            b'(' => {
                paren_depth = 1;
                if struct_depth.saturating_add(paren_depth) > MAX_PDF_NESTING_DEPTH {
                    return Err(parse_failed(
                        "PDF nesting depth exceeds maximum allowed limit (64)",
                    ));
                }
                i += 1;
            }
            b'[' => {
                struct_depth += 1;
                if struct_depth > MAX_PDF_NESTING_DEPTH {
                    return Err(parse_failed(
                        "PDF nesting depth exceeds maximum allowed limit (64)",
                    ));
                }
                i += 1;
            }
            b']' => {
                struct_depth = struct_depth.saturating_sub(1);
                i += 1;
            }
            b'<' => {
                if i + 1 < len && bytes[i + 1] == b'<' {
                    struct_depth += 1;
                    if struct_depth > MAX_PDF_NESTING_DEPTH {
                        return Err(parse_failed(
                            "PDF nesting depth exceeds maximum allowed limit (64)",
                        ));
                    }
                    i += 2;
                } else {
                    i += 1;
                    while i < len {
                        let hb = bytes[i];
                        if hb == b'>' {
                            i += 1;
                            break;
                        }
                        if hb.is_ascii_hexdigit() || is_pdf_whitespace(hb) {
                            i += 1;
                        } else {
                            break;
                        }
                    }
                }
            }
            b'>' => {
                if i + 1 < len && bytes[i + 1] == b'>' {
                    struct_depth = struct_depth.saturating_sub(1);
                    i += 2;
                } else {
                    i += 1;
                }
            }
            b's' if struct_depth == 0
                && (i == 0 || is_pdf_delim_or_ws(bytes[i - 1]))
                && bytes[i..].starts_with(b"stream") =>
            {
                let after = i + 6;
                let stream_body_start =
                    if after + 1 < len && bytes[after] == b'\r' && bytes[after + 1] == b'\n' {
                        Some(after + 2)
                    } else if after < len && bytes[after] == b'\n' {
                        Some(after + 1)
                    } else {
                        None
                    };
                if let Some(body_start) = stream_body_start {
                    let Some(end_offset) = find_pdf_endstream(&bytes[body_start..]) else {
                        return Err(parse_failed("Unterminated PDF stream object"));
                    };
                    i = body_start + end_offset;
                } else {
                    i += 1;
                }
            }
            _ => {
                i += 1;
            }
        }
    }

    Ok(())
}

fn find_pdf_endstream(slice: &[u8]) -> Option<usize> {
    let needle = b"endstream";
    let mut pos = 0usize;
    while pos + needle.len() <= slice.len() {
        let rel = find_subslice(&slice[pos..], needle)?;
        let idx = pos + rel;
        let after = idx + needle.len();
        if after == slice.len() || is_pdf_delim_or_ws(slice[after]) {
            return Some(after);
        }
        pos = idx + 1;
    }
    None
}

fn is_pdf_whitespace(b: u8) -> bool {
    matches!(b, 0x00 | 0x09 | 0x0A | 0x0C | 0x0D | 0x20)
}

fn is_pdf_delim_or_ws(b: u8) -> bool {
    is_pdf_whitespace(b)
        || matches!(
            b,
            b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
        )
}

/// Iteratively removes dangerous active PDF dictionary entries (`/JS`, `/JavaScript`,
/// `/OpenAction`, `/AA`, `/Launch`, `/SubmitForm`, `/ImportData`, `/RichMedia`) across
/// `doc.trailer` and every object in `doc.objects`, returning the total removed entry count.
pub fn strip_dangerous_pdf_actions(doc: &mut PdfDocument) -> usize {
    let mut removed = strip_dangerous_from_pdf_dict(&mut doc.trailer);
    for obj in doc.objects.values_mut() {
        removed += strip_dangerous_from_pdf_object(obj);
    }
    removed
}

fn strip_dangerous_from_pdf_dict(dict: &mut PdfDictionary) -> usize {
    let mut removed = 0usize;
    for key in DANGEROUS_PDF_KEYS {
        if dict.remove(key).is_some() {
            removed += 1;
        }
    }
    for (_, val) in dict.iter_mut() {
        removed += strip_dangerous_from_pdf_object(val);
    }
    removed
}

fn strip_dangerous_from_pdf_object(root: &mut PdfObject) -> usize {
    let mut removed = 0usize;
    let mut stack: Vec<(&mut PdfObject, usize)> = vec![(root, 0)];
    while let Some((obj, depth)) = stack.pop() {
        if depth > MAX_PDF_OBJECT_WALK_DEPTH {
            continue;
        }
        match obj {
            PdfObject::Dictionary(dict) => {
                for key in DANGEROUS_PDF_KEYS {
                    if dict.remove(key).is_some() {
                        removed += 1;
                    }
                }
                for (_, val) in dict.iter_mut() {
                    stack.push((val, depth + 1));
                }
            }
            PdfObject::Stream(stream) => {
                for key in DANGEROUS_PDF_KEYS {
                    if stream.dict.remove(key).is_some() {
                        removed += 1;
                    }
                }
                for (_, val) in stream.dict.iter_mut() {
                    stack.push((val, depth + 1));
                }
            }
            PdfObject::Array(items) => {
                for item in items.iter_mut() {
                    stack.push((item, depth + 1));
                }
            }
            _ => {}
        }
    }
    removed
}

#[derive(Default)]
struct PdfInfoMetadata {
    title: Option<String>,
    author: Option<String>,
    subject: Option<String>,
    producer: Option<String>,
}

/// Parses a PDF document into one `ParsedChapter` per page (`chapter_index = 0..num_pages`),
/// applying nesting-depth pre-scan, `catch_unwind`, encryption rejection, object count cap,
/// dangerous action stripping, and cumulative stream decompression budget enforcement.
pub fn parse_pdf(bytes: &[u8], fallback_title: Option<&str>) -> LumiResult<ParsedLibraryBook> {
    if bytes.is_empty() {
        return Err(parse_failed("PDF document is empty"));
    }
    if bytes.len() > MAX_ARCHIVE_BYTES {
        return Err(quota_exceeded("PDF document exceeds 200 MiB limit"));
    }
    if !bytes.starts_with(b"%PDF-") {
        return Err(parse_failed("Missing %PDF- file header"));
    }

    // Gate 1 H10: Reject pathological bracket/dict/paren nesting BEFORE entering `lopdf`.
    prescan_pdf_nesting_depth(bytes)?;

    let loaded = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        PdfDocument::load_mem(bytes)
    }))
    .map_err(|_| parse_failed("PDF parser panicked on malformed document"))?;
    let mut doc = loaded.map_err(|err| parse_failed(format!("Failed to parse PDF: {err}")))?;

    if doc.is_encrypted() || doc.trailer.get(b"Encrypt").is_ok() {
        return Err(parse_failed("Encrypted PDF documents are not supported"));
    }
    if doc.objects.len() > MAX_PDF_OBJECTS {
        return Err(quota_exceeded(format!(
            "PDF object count exceeds limit ({MAX_PDF_OBJECTS})"
        )));
    }

    let stripped_dangerous_actions = strip_dangerous_pdf_actions(&mut doc);
    let info = extract_pdf_info_metadata(&doc);

    let pages = doc.get_pages();
    if pages.is_empty() {
        return Err(parse_failed("PDF document contains no pages"));
    }
    if pages.len() > MAX_CHAPTERS_PER_BOOK {
        return Err(quota_exceeded(format!(
            "PDF page count exceeds maximum chapter limit ({MAX_CHAPTERS_PER_BOOK})"
        )));
    }

    let mut page_id_to_chapter: HashMap<ObjectId, u32> = HashMap::with_capacity(pages.len());
    for (idx, (_, &page_id)) in pages.iter().enumerate() {
        page_id_to_chapter.insert(page_id, idx as u32);
    }

    let mut checked_streams: HashSet<ObjectId> = HashSet::new();
    let mut cumulative_stream_bytes = 0usize;
    let mut chapters: Vec<ParsedChapter> = Vec::with_capacity(pages.len());

    for (idx, (&page_num, &page_id)) in pages.iter().enumerate() {
        let chapter_index = idx as u32;
        let budget_before_page = MAX_PDF_STREAM_BYTES.saturating_sub(cumulative_stream_bytes);
        if budget_before_page == 0 {
            return Err(quota_exceeded(
                "PDF cumulative stream decompression exceeds 200 MiB budget",
            ));
        }

        account_page_stream_bytes(
            &doc,
            page_id,
            &mut checked_streams,
            &mut cumulative_stream_bytes,
        )?;

        let page_limit = budget_before_page.min(MAX_PDF_PAGE_STREAM_BYTES);
        let raw_text = match doc.extract_text_with_limit(&[page_num], page_limit) {
            Ok(text) => text,
            Err(err) => {
                let msg = err.to_string().to_ascii_lowercase();
                if msg.contains("limit") || msg.contains("memory") {
                    return Err(quota_exceeded(
                        "PDF page stream decompression exceeds security budget",
                    ));
                }
                String::new()
            }
        };

        let normalized = normalize_plain_text(&raw_text);
        let plain_text = if normalized.is_empty() {
            format!("[Page {page_num}]")
        } else {
            normalized
        };
        let content_html = plain_text_to_paragraphs_html(&plain_text);
        let content_sha256 = chapter_content_sha256(&plain_text);
        let coordinates = build_coordinates(chapter_index, &plain_text);

        chapters.push(ParsedChapter {
            chapter_index,
            title: format!("Page {page_num}"),
            content_html,
            plain_text,
            content_sha256,
            is_nonlinear: false,
            source_href: Some(format!("page-{page_num}")),
            chapter_key: format!("pdf:page:{page_num}"),
            coordinates,
        });
    }

    let mut toc = extract_pdf_outlines_toc(&doc, &page_id_to_chapter, pages.len());
    if toc.is_empty() {
        for ch in chapters.iter().take(MAX_TOC_ENTRIES) {
            toc.push(TocEntry {
                title: ch.title.clone(),
                chapter_index: ch.chapter_index,
                block_index: None,
                level: 1,
                href: ch.source_href.clone(),
            });
        }
    }

    let title = info
        .title
        .filter(|t| !t.trim().is_empty())
        .or_else(|| {
            fallback_title
                .map(normalize_plain_text)
                .filter(|t| !t.is_empty())
        })
        .unwrap_or_else(|| "Untitled PDF".to_string());

    let summary = info
        .subject
        .filter(|s| !s.trim().is_empty())
        .map(|s| make_excerpt(&s, 300))
        .or_else(|| chapters.first().map(|c| make_excerpt(&c.plain_text, 280)))
        .unwrap_or_default();

    Ok(ParsedLibraryBook {
        format: LibraryFormat::Pdf,
        title,
        author: info.author,
        summary,
        language: None,
        isbn: None,
        publisher: info.producer,
        toc,
        chapters,
        stripped_dangerous_actions,
    })
}

fn account_page_stream_bytes(
    doc: &PdfDocument,
    page_id: ObjectId,
    checked: &mut HashSet<ObjectId>,
    cumulative: &mut usize,
) -> LumiResult<()> {
    let Ok(page_obj) = doc.get_object(page_id) else {
        return Ok(());
    };
    let Ok(page_dict) = page_obj.as_dict() else {
        return Ok(());
    };
    let Ok(contents) = page_dict.get(b"Contents") else {
        return Ok(());
    };

    let mut stream_ids: Vec<ObjectId> = Vec::new();
    match contents {
        PdfObject::Reference(id) => stream_ids.push(*id),
        PdfObject::Array(items) => {
            for item in items.iter().take(1_024) {
                if let Ok(id) = item.as_reference() {
                    stream_ids.push(id);
                }
            }
        }
        PdfObject::Stream(stream) => {
            charge_pdf_stream(stream, cumulative)?;
        }
        _ => {}
    }

    for sid in stream_ids {
        if !checked.insert(sid) {
            continue;
        }
        if let Ok(PdfObject::Stream(stream)) = doc.get_object(sid) {
            charge_pdf_stream(stream, cumulative)?;
        }
    }
    Ok(())
}

fn charge_pdf_stream(stream: &lopdf::Stream, cumulative: &mut usize) -> LumiResult<()> {
    let remaining = MAX_PDF_STREAM_BYTES.saturating_sub(*cumulative);
    if remaining == 0 {
        return Err(quota_exceeded(
            "PDF cumulative stream decompression exceeds 200 MiB budget",
        ));
    }
    if stream.is_compressed() {
        let cap = remaining.min(MAX_PDF_PAGE_STREAM_BYTES);
        match stream.decompressed_content_with_limit(cap) {
            Ok(decoded) => {
                *cumulative = cumulative.saturating_add(decoded.len());
            }
            Err(err) => {
                let msg = err.to_string().to_ascii_lowercase();
                if msg.contains("limit") || msg.contains("memory") {
                    return Err(quota_exceeded(
                        "PDF compressed stream exceeds decompression budget",
                    ));
                }
                *cumulative = cumulative.saturating_add(stream.content.len());
            }
        }
    } else {
        *cumulative = cumulative.saturating_add(stream.content.len());
    }
    if *cumulative > MAX_PDF_STREAM_BYTES {
        return Err(quota_exceeded(
            "PDF cumulative stream size exceeds 200 MiB budget",
        ));
    }
    Ok(())
}

fn resolve_pdf_dict<'a>(doc: &'a PdfDocument, obj: &'a PdfObject) -> Option<&'a PdfDictionary> {
    match obj {
        PdfObject::Dictionary(d) => Some(d),
        PdfObject::Reference(id) => doc.get_object(*id).ok()?.as_dict().ok(),
        _ => None,
    }
}

fn extract_pdf_info_metadata(doc: &PdfDocument) -> PdfInfoMetadata {
    let mut meta = PdfInfoMetadata::default();
    let Ok(info_obj) = doc.trailer.get(b"Info") else {
        return meta;
    };
    let Some(info_dict) = resolve_pdf_dict(doc, info_obj) else {
        return meta;
    };

    let read_field = |key: &[u8]| -> Option<String> {
        let raw_obj = info_dict.get(key).ok()?;
        let bytes = match raw_obj {
            PdfObject::Reference(id) => doc.get_object(*id).ok()?.as_str().ok()?,
            other => other.as_str().ok()?,
        };
        let norm = normalize_plain_text(&decode_pdf_text_bytes(bytes));
        if norm.is_empty() {
            None
        } else {
            Some(norm)
        }
    };

    meta.title = read_field(b"Title");
    meta.author = read_field(b"Author");
    meta.subject = read_field(b"Subject");
    meta.producer = read_field(b"Producer").or_else(|| read_field(b"Creator"));
    meta
}

fn extract_pdf_outlines_toc(
    doc: &PdfDocument,
    page_id_to_chapter: &HashMap<ObjectId, u32>,
    total_pages: usize,
) -> Vec<TocEntry> {
    let Ok(root_obj) = doc.trailer.get(b"Root") else {
        return Vec::new();
    };
    let Some(catalog) = resolve_pdf_dict(doc, root_obj) else {
        return Vec::new();
    };
    let Ok(outlines_obj) = catalog.get(b"Outlines") else {
        return Vec::new();
    };
    let Some(outlines_dict) = resolve_pdf_dict(doc, outlines_obj) else {
        return Vec::new();
    };
    let Ok(first_id) = outlines_dict
        .get(b"First")
        .and_then(PdfObject::as_reference)
    else {
        return Vec::new();
    };

    let mut toc = Vec::new();
    let mut visited: HashSet<ObjectId> = HashSet::new();
    let mut stack: Vec<(ObjectId, u32)> = vec![(first_id, 1)];

    while let Some((node_id, level)) = stack.pop() {
        if toc.len() >= MAX_TOC_ENTRIES || visited.len() >= MAX_TOC_ENTRIES * 2 {
            break;
        }
        if level > MAX_PDF_OUTLINE_DEPTH || !visited.insert(node_id) {
            continue;
        }
        let Ok(node_dict) = doc.get_object(node_id).and_then(PdfObject::as_dict) else {
            continue;
        };

        // Push sibling first so LIFO stack explores children before next sibling (preorder).
        if let Ok(next_id) = node_dict.get(b"Next").and_then(PdfObject::as_reference) {
            stack.push((next_id, level));
        }
        if let Ok(child_id) = node_dict.get(b"First").and_then(PdfObject::as_reference) {
            stack.push((child_id, level.saturating_add(1)));
        }

        let title = node_dict
            .get(b"Title")
            .ok()
            .and_then(|o| match o {
                PdfObject::Reference(id) => doc.get_object(*id).ok()?.as_str().ok(),
                other => other.as_str().ok(),
            })
            .map(decode_pdf_text_bytes)
            .map(|s| normalize_plain_text(&s))
            .unwrap_or_default();
        if title.is_empty() {
            continue;
        }

        if let Some(chapter_index) =
            resolve_outline_target_chapter(doc, node_dict, page_id_to_chapter, total_pages)
        {
            toc.push(TocEntry {
                title,
                chapter_index,
                block_index: None,
                level,
                href: Some(format!("page-{}", chapter_index + 1)),
            });
        }
    }

    toc
}

fn resolve_outline_target_chapter(
    doc: &PdfDocument,
    node_dict: &PdfDictionary,
    page_id_to_chapter: &HashMap<ObjectId, u32>,
    total_pages: usize,
) -> Option<u32> {
    if let Ok(dest) = node_dict.get(b"Dest") {
        if let Some(idx) = resolve_pdf_dest_array(doc, dest, page_id_to_chapter, total_pages) {
            return Some(idx);
        }
    }
    if let Ok(action_obj) = node_dict.get(b"A") {
        if let Some(action_dict) = resolve_pdf_dict(doc, action_obj) {
            let is_goto = action_dict
                .get(b"S")
                .and_then(PdfObject::as_name)
                .is_ok_and(|n| n == b"GoTo");
            if is_goto {
                if let Ok(d_obj) = action_dict.get(b"D") {
                    return resolve_pdf_dest_array(doc, d_obj, page_id_to_chapter, total_pages);
                }
            }
        }
    }
    None
}

fn resolve_pdf_dest_array(
    doc: &PdfDocument,
    dest_obj: &PdfObject,
    page_id_to_chapter: &HashMap<ObjectId, u32>,
    total_pages: usize,
) -> Option<u32> {
    let arr = match dest_obj {
        PdfObject::Array(a) => a,
        PdfObject::Reference(id) => doc.get_object(*id).ok()?.as_array().ok()?,
        _ => return None,
    };
    let first = arr.first()?;
    if let Ok(page_id) = first.as_reference() {
        return page_id_to_chapter.get(&page_id).copied();
    }
    if let Ok(page_idx) = first.as_i64() {
        if page_idx >= 0 && (page_idx as usize) < total_pages {
            return Some(page_idx as u32);
        }
    }
    None
}

fn decode_pdf_text_bytes(raw: &[u8]) -> String {
    if let Some(rest) = raw.strip_prefix(&[0xFE, 0xFF]) {
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(u16::from_be_bytes)
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if let Some(rest) = raw.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(rest).into_owned();
    }
    if let Ok(utf8) = std::str::from_utf8(raw) {
        return utf8.to_string();
    }
    // Fallback Latin-1 / PDFDocEncoding single-byte mapping.
    raw.iter().map(|&b| char::from(b)).collect()
}

// ==================== MARKDOWN PARSER (H9) ====================

struct MarkdownSection {
    title: Option<String>,
    body: String,
}

struct MarkdownHeading {
    level: u32,
    title: String,
    id: String,
}

/// Parses a Markdown document into chapters split on top-level ATX `# Heading 1` lines (ignoring
/// `#` inside ```` ``` ```` or `~~~` fenced code blocks), renders via `pulldown-cmark`, sanitizes
/// HTML with `sanitize_book_chapter_html`, and extracts nested `##` / `###` TOC headings.
pub fn parse_markdown(raw_md: &str, fallback_title: Option<&str>) -> LumiResult<ParsedLibraryBook> {
    if raw_md.len() > MAX_ARCHIVE_BYTES {
        return Err(quota_exceeded("Markdown document exceeds 200 MiB limit"));
    }
    let cleaned_input = raw_md.strip_prefix('\u{FEFF}').unwrap_or(raw_md);
    if cleaned_input.trim().is_empty() {
        return Err(parse_failed("Markdown document is empty"));
    }

    let sections = split_markdown_chapters_by_h1(cleaned_input);
    if sections.is_empty() {
        return Err(parse_failed(
            "Markdown document contains no readable content",
        ));
    }
    if sections.len() > MAX_CHAPTERS_PER_BOOK {
        return Err(quota_exceeded(format!(
            "Markdown chapter count exceeds limit ({MAX_CHAPTERS_PER_BOOK})"
        )));
    }

    let clean_fallback = fallback_title
        .map(normalize_plain_text)
        .filter(|t| !t.is_empty());

    let mut chapters: Vec<ParsedChapter> = Vec::with_capacity(sections.len());
    let mut toc: Vec<TocEntry> = Vec::new();

    for (idx, section) in sections.into_iter().enumerate() {
        let chapter_index = idx as u32;
        let (raw_html, headings) = render_markdown_events_to_html(&section.body, chapter_index);
        let sanitized = sanitize_book_chapter_html(&raw_html, chapter_index, None, None, None);
        let content_sha256 = chapter_content_sha256(&sanitized.plain_text);

        let chapter_title = section
            .title
            .map(|t| normalize_plain_text(&t))
            .filter(|t| !t.is_empty())
            .or_else(|| headings.first().map(|h| h.title.clone()))
            .or_else(|| {
                if chapter_index == 0 {
                    clean_fallback.clone()
                } else {
                    None
                }
            })
            .unwrap_or_else(|| {
                if chapter_index == 0 {
                    "Introduction".to_string()
                } else {
                    format!("Chapter {}", chapter_index + 1)
                }
            });

        let has_level1 = headings.iter().any(|h| h.level == 1);
        if !has_level1 && toc.len() < MAX_TOC_ENTRIES {
            toc.push(TocEntry {
                title: chapter_title.clone(),
                chapter_index,
                block_index: Some(0),
                level: 1,
                href: Some(format!("#lumi-ch-{chapter_index}")),
            });
        }
        for heading in headings {
            if toc.len() >= MAX_TOC_ENTRIES {
                break;
            }
            let block_index = find_heading_block_index(
                &sanitized.plain_text,
                &sanitized.coordinates,
                &heading.title,
            );
            toc.push(TocEntry {
                title: heading.title,
                chapter_index,
                block_index,
                level: heading.level,
                href: Some(format!("#{}", heading.id)),
            });
        }

        chapters.push(ParsedChapter {
            chapter_index,
            title: chapter_title,
            content_html: sanitized.content_html,
            plain_text: sanitized.plain_text,
            content_sha256,
            is_nonlinear: false,
            source_href: None,
            chapter_key: format!("md:chapter:{chapter_index}"),
            coordinates: sanitized.coordinates,
        });
    }

    let title = clean_fallback
        .or_else(|| chapters.first().map(|c| c.title.clone()))
        .unwrap_or_else(|| "Untitled Document".to_string());

    let summary = chapters
        .iter()
        .find(|c| !c.plain_text.is_empty())
        .map(|c| make_excerpt(&c.plain_text, 280))
        .unwrap_or_default();

    Ok(ParsedLibraryBook {
        format: LibraryFormat::Markdown,
        title,
        author: None,
        summary,
        language: None,
        isbn: None,
        publisher: None,
        toc,
        chapters,
        stripped_dangerous_actions: 0,
    })
}

fn split_markdown_chapters_by_h1(raw_md: &str) -> Vec<MarkdownSection> {
    let mut sections: Vec<MarkdownSection> = Vec::new();
    let mut current_title: Option<String> = None;
    let mut current_body = String::new();
    let mut fence: Option<(u8, usize)> = None;
    let mut saw_any_h1 = false;

    for line in raw_md.split_inclusive('\n') {
        let stripped_eol = line.trim_end_matches(['\r', '\n']);
        let leading_spaces = stripped_eol.bytes().take_while(|&b| b == b' ').count();

        if let Some((fence_char, fence_len)) = fence {
            if leading_spaces <= 3 {
                let rest = &stripped_eol[leading_spaces..];
                let run = rest.bytes().take_while(|&b| b == fence_char).count();
                if run >= fence_len && rest[run..].bytes().all(|b| b == b' ' || b == b'\t') {
                    fence = None;
                }
            }
            current_body.push_str(line);
            continue;
        }

        if leading_spaces <= 3 {
            let rest = &stripped_eol[leading_spaces..];
            if let Some(opened) = detect_opening_fence(rest) {
                fence = Some(opened);
                current_body.push_str(line);
                continue;
            }
            if let Some(h1_title) = parse_atx_h1_title(rest) {
                saw_any_h1 = true;
                if !current_body.trim().is_empty() || current_title.is_some() {
                    sections.push(MarkdownSection {
                        title: current_title.take(),
                        body: std::mem::take(&mut current_body),
                    });
                } else {
                    current_body.clear();
                }
                current_title = if h1_title.is_empty() {
                    None
                } else {
                    Some(h1_title)
                };
                current_body.push_str(line);
                continue;
            }
        }

        current_body.push_str(line);
    }

    if !saw_any_h1 {
        return vec![MarkdownSection {
            title: None,
            body: raw_md.to_string(),
        }];
    }

    if !current_body.trim().is_empty() || current_title.is_some() {
        sections.push(MarkdownSection {
            title: current_title,
            body: current_body,
        });
    }

    sections
}

fn detect_opening_fence(trimmed_line: &str) -> Option<(u8, usize)> {
    let first = *trimmed_line.as_bytes().first()?;
    if first == b'`' {
        let run = trimmed_line.bytes().take_while(|&b| b == b'`').count();
        if run >= 3 && !trimmed_line[run..].contains('`') {
            return Some((b'`', run));
        }
    } else if first == b'~' {
        let run = trimmed_line.bytes().take_while(|&b| b == b'~').count();
        if run >= 3 {
            return Some((b'~', run));
        }
    }
    None
}

fn parse_atx_h1_title(trimmed_line: &str) -> Option<String> {
    let after_hash = trimmed_line.strip_prefix('#')?;
    let body = if after_hash.is_empty() {
        ""
    } else {
        let rest = after_hash.strip_prefix([' ', '\t'])?;
        rest.trim()
    };

    // Strip optional CommonMark closing `#` sequence preceded by space/tab.
    let without_trailing_hashes = body.trim_end_matches('#');
    let clean = if without_trailing_hashes.len() < body.len()
        && (without_trailing_hashes.is_empty() || without_trailing_hashes.ends_with([' ', '\t']))
    {
        without_trailing_hashes.trim()
    } else {
        body
    };
    Some(clean.to_string())
}

fn heading_level_num(level: HeadingLevel) -> u32 {
    match level {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

/// Renders `pulldown-cmark` events directly into HTML without requiring the optional
/// `pulldown-cmark/html` feature flag (compatible with `default-features = false`).
fn render_markdown_events_to_html(md: &str, chapter_index: u32) -> (String, Vec<MarkdownHeading>) {
    let mut options = MdOptions::empty();
    options.insert(MdOptions::ENABLE_TABLES);
    options.insert(MdOptions::ENABLE_STRIKETHROUGH);
    options.insert(MdOptions::ENABLE_TASKLISTS);
    options.insert(MdOptions::ENABLE_FOOTNOTES);

    let mut out = String::with_capacity(md.len());
    let mut headings: Vec<MarkdownHeading> = Vec::new();
    let mut in_table_head = false;
    let mut in_table_body = false;
    let mut in_metadata = false;
    let mut active_heading: Option<(u32, String, String)> = None;
    let mut pending_image: Option<(String, String)> = None;
    let mut image_depth = 0usize;

    for event in MdParser::new_ext(md, options) {
        if in_metadata {
            if matches!(event, MdEvent::End(MdTagEnd::MetadataBlock(_))) {
                in_metadata = false;
            }
            continue;
        }

        if image_depth > 0 {
            match event {
                MdEvent::Start(MdTag::Image { .. }) => image_depth += 1,
                MdEvent::End(MdTagEnd::Image) => {
                    image_depth -= 1;
                    if image_depth == 0 {
                        if let Some((url, alt)) = pending_image.take() {
                            out.push_str("<img src=\"");
                            out.push_str(&escape_html_attr(&url));
                            out.push('"');
                            let trimmed_alt = alt.trim();
                            if !trimmed_alt.is_empty() {
                                out.push_str(" alt=\"");
                                out.push_str(&escape_html_attr(trimmed_alt));
                                out.push('"');
                            }
                            out.push('>');
                        }
                    }
                }
                MdEvent::Text(t) | MdEvent::Code(t) => {
                    if let Some((_, ref mut alt)) = pending_image {
                        alt.push_str(&t);
                    }
                }
                MdEvent::SoftBreak | MdEvent::HardBreak => {
                    if let Some((_, ref mut alt)) = pending_image {
                        alt.push(' ');
                    }
                }
                _ => {}
            }
            continue;
        }

        match event {
            MdEvent::Start(tag) => match tag {
                MdTag::Paragraph => out.push_str("<p>"),
                MdTag::Heading { level, id, .. } => {
                    let lvl = heading_level_num(level);
                    let heading_id = id
                        .as_deref()
                        .and_then(sanitize_anchor_id)
                        .unwrap_or_else(|| format!("sec-{chapter_index}-{}", headings.len()));
                    out.push_str("<h");
                    out.push_str(&lvl.to_string());
                    out.push_str(" id=\"");
                    out.push_str(&heading_id);
                    out.push_str("\">");
                    active_heading = Some((lvl, heading_id, String::new()));
                }
                MdTag::BlockQuote(_) => out.push_str("<blockquote>"),
                MdTag::CodeBlock(_) => out.push_str("<pre><code>"),
                MdTag::HtmlBlock => {}
                MdTag::List(Some(_)) => out.push_str("<ol>"),
                MdTag::List(None) => out.push_str("<ul>"),
                MdTag::Item => out.push_str("<li>"),
                MdTag::FootnoteDefinition(label) => {
                    let clean_id = sanitize_anchor_id(&format!("fn-{label}"))
                        .unwrap_or_else(|| format!("fn-ref-{chapter_index}"));
                    out.push_str("<aside id=\"");
                    out.push_str(&clean_id);
                    out.push_str("\">");
                }
                MdTag::Table(_) => {
                    in_table_head = false;
                    in_table_body = false;
                    out.push_str("<table>");
                }
                MdTag::TableHead => {
                    in_table_head = true;
                    out.push_str("<thead><tr>");
                }
                MdTag::TableRow => {
                    if !in_table_body {
                        out.push_str("<tbody>");
                        in_table_body = true;
                    }
                    out.push_str("<tr>");
                }
                MdTag::TableCell => {
                    if in_table_head {
                        out.push_str("<th>");
                    } else {
                        out.push_str("<td>");
                    }
                }
                MdTag::Emphasis => out.push_str("<em>"),
                MdTag::Strong => out.push_str("<strong>"),
                MdTag::Strikethrough => out.push_str("<del>"),
                MdTag::Link { dest_url, .. } => {
                    out.push_str("<a href=\"");
                    out.push_str(&escape_html_attr(&dest_url));
                    out.push_str("\">");
                }
                MdTag::Image { dest_url, .. } => {
                    image_depth = 1;
                    pending_image = Some((dest_url.into_string(), String::new()));
                }
                MdTag::MetadataBlock(_) => in_metadata = true,
                _ => {}
            },
            MdEvent::End(tag_end) => match tag_end {
                MdTagEnd::Paragraph => out.push_str("</p>\n"),
                MdTagEnd::Heading(level) => {
                    let lvl = heading_level_num(level);
                    out.push_str("</h");
                    out.push_str(&lvl.to_string());
                    out.push_str(">\n");
                    if let Some((h_lvl, h_id, raw_title)) = active_heading.take() {
                        let clean = normalize_plain_text(&raw_title);
                        if !clean.is_empty() {
                            headings.push(MarkdownHeading {
                                level: h_lvl,
                                title: clean,
                                id: h_id,
                            });
                        }
                    }
                }
                MdTagEnd::BlockQuote(_) => out.push_str("</blockquote>\n"),
                MdTagEnd::CodeBlock => out.push_str("</code></pre>\n"),
                MdTagEnd::HtmlBlock => {}
                MdTagEnd::List(true) => out.push_str("</ol>\n"),
                MdTagEnd::List(false) => out.push_str("</ul>\n"),
                MdTagEnd::Item => out.push_str("</li>\n"),
                MdTagEnd::FootnoteDefinition => out.push_str("</aside>\n"),
                MdTagEnd::Table => {
                    if in_table_body {
                        out.push_str("</tbody>");
                        in_table_body = false;
                    }
                    in_table_head = false;
                    out.push_str("</table>\n");
                }
                MdTagEnd::TableHead => {
                    out.push_str("</tr></thead>\n");
                    in_table_head = false;
                }
                MdTagEnd::TableRow => out.push_str("</tr>\n"),
                MdTagEnd::TableCell => {
                    if in_table_head {
                        out.push_str("</th>");
                    } else {
                        out.push_str("</td>");
                    }
                }
                MdTagEnd::Emphasis => out.push_str("</em>"),
                MdTagEnd::Strong => out.push_str("</strong>"),
                MdTagEnd::Strikethrough => out.push_str("</del>"),
                MdTagEnd::Link => out.push_str("</a>"),
                _ => {}
            },
            MdEvent::Text(text) => {
                out.push_str(&escape_html_text(&text));
                if let Some((_, _, ref mut buf)) = active_heading {
                    buf.push_str(&text);
                }
            }
            MdEvent::Code(code) => {
                out.push_str("<code>");
                out.push_str(&escape_html_text(&code));
                out.push_str("</code>");
                if let Some((_, _, ref mut buf)) = active_heading {
                    buf.push_str(&code);
                }
            }
            MdEvent::Html(html) | MdEvent::InlineHtml(html) => {
                // Passed through so `sanitize_book_chapter_html` applies the unified H9 policy.
                out.push_str(&html);
            }
            MdEvent::FootnoteReference(label) => {
                let target = sanitize_anchor_id(&format!("fn-{label}"))
                    .unwrap_or_else(|| format!("fn-ref-{chapter_index}"));
                out.push_str("<sup><a href=\"#");
                out.push_str(&target);
                out.push_str("\">[");
                out.push_str(&escape_html_text(&label));
                out.push_str("]</a></sup>");
            }
            MdEvent::SoftBreak => {
                out.push('\n');
                if let Some((_, _, ref mut buf)) = active_heading {
                    buf.push(' ');
                }
            }
            MdEvent::HardBreak => {
                out.push_str("<br>\n");
                if let Some((_, _, ref mut buf)) = active_heading {
                    buf.push(' ');
                }
            }
            MdEvent::Rule => out.push_str("<hr>\n"),
            MdEvent::TaskListMarker(checked) => {
                if checked {
                    out.push_str("[x] ");
                } else {
                    out.push_str("[ ] ");
                }
            }
            _ => {}
        }
    }

    (out, headings)
}

fn find_heading_block_index(
    plain_text: &str,
    coords: &DocumentCoordinates,
    heading_title: &str,
) -> Option<u32> {
    if heading_title.is_empty() || plain_text.is_empty() {
        return None;
    }
    let byte_pos = plain_text.find(heading_title)?;
    let char_pos = plain_text[..byte_pos].chars().count() as u32;
    let idx = coords
        .block_offsets
        .partition_point(|&off| off <= char_pos)
        .saturating_sub(1);
    Some(idx as u32)
}

// ==================== FORMAT AUTO-DETECTION & COMMAND BUILDER (H3) ====================

/// Detects the `LibraryFormat` of an uploaded document using magic bytes, filename extension,
/// MIME media type, and lightweight RFC 822 / UTF-8 heuristics.
pub fn detect_library_format(
    filename: &str,
    mime: Option<&str>,
    bytes: &[u8],
) -> LumiResult<LibraryFormat> {
    let base_name = filename.rsplit(['/', '\\']).next().unwrap_or(filename);
    let ext = base_name
        .rsplit_once('.')
        .map(|(_, e)| e.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let clean_mime = mime
        .and_then(|m| m.split(';').next())
        .map(|m| m.trim().to_ascii_lowercase())
        .unwrap_or_default();

    if bytes.starts_with(b"%PDF-") || ext == "pdf" || clean_mime == "application/pdf" {
        return Ok(LibraryFormat::Pdf);
    }

    if bytes.starts_with(b"PK\x03\x04") || bytes.starts_with(b"PK\x05\x06") {
        let head = &bytes[..bytes.len().min(128)];
        let has_epub_mimetype = find_subslice(head, b"application/epub+zip").is_some();
        if has_epub_mimetype
            || ext == "epub"
            || clean_mime == "application/epub+zip"
            || zip_looks_like_epub(bytes)
        {
            return Ok(LibraryFormat::Epub);
        }
    }
    if ext == "epub" || clean_mime == "application/epub+zip" {
        return Ok(LibraryFormat::Epub);
    }

    if ext == "eml" || clean_mime == "message/rfc822" {
        return Ok(LibraryFormat::Email);
    }

    let explicit_md = matches!(ext.as_str(), "md" | "markdown" | "mdown" | "mkd")
        || matches!(clean_mime.as_str(), "text/markdown" | "text/x-markdown");
    if explicit_md {
        return Ok(LibraryFormat::Markdown);
    }

    if !matches!(ext.as_str(), "txt") && looks_like_rfc822(bytes) {
        return Ok(LibraryFormat::Email);
    }

    if ext == "txt" || clean_mime == "text/plain" {
        return Ok(LibraryFormat::Markdown);
    }

    if !bytes.is_empty() && !bytes.contains(&0) && std::str::from_utf8(bytes).is_ok() {
        return Ok(LibraryFormat::Markdown);
    }

    Err(validation_failed(
        "Unsupported or unrecognized library file format",
    ))
}

fn zip_looks_like_epub(bytes: &[u8]) -> bool {
    if bytes.len() > MAX_ARCHIVE_BYTES {
        return false;
    }
    let Ok(mut archive) = ZipArchive::new(Cursor::new(bytes)) else {
        return false;
    };
    let limit = archive.len().min(MAX_ZIP_ENTRIES);
    for idx in 0..limit {
        let Ok(file) = archive.by_index(idx) else {
            return false;
        };
        if file.name().eq_ignore_ascii_case("META-INF/container.xml") {
            return true;
        }
        if file.name() == "mimetype" && file.size() <= 128 {
            let mut buf = Vec::new();
            if file.take(128).read_to_end(&mut buf).is_ok()
                && std::str::from_utf8(&buf).is_ok_and(|s| s.trim() == "application/epub+zip")
            {
                return true;
            }
        }
    }
    false
}

fn looks_like_rfc822(bytes: &[u8]) -> bool {
    if bytes.is_empty() || bytes[..bytes.len().min(4096)].contains(&0) {
        return false;
    }
    let sample = &bytes[..bytes.len().min(4096)];
    let Ok(text) = std::str::from_utf8(sample) else {
        return false;
    };
    let mut matched_headers = 0usize;
    let mut seen: HashSet<&'static str> = HashSet::new();
    for line in text.lines() {
        let trimmed = line.trim_end_matches('\r');
        if trimmed.is_empty() {
            break;
        }
        if trimmed.starts_with([' ', '\t']) {
            continue;
        }
        let Some((name, _)) = trimmed.split_once(':') else {
            return false;
        };
        let key = match name.trim().to_ascii_lowercase().as_str() {
            "from" => Some("from"),
            "to" => Some("to"),
            "subject" => Some("subject"),
            "date" => Some("date"),
            "mime-version" => Some("mime-version"),
            "message-id" => Some("message-id"),
            "content-type" => Some("content-type"),
            _ => None,
        };
        if let Some(k) = key {
            if seen.insert(k) {
                matched_headers += 1;
            }
        }
    }
    matched_headers >= 2
}

/// Parses raw library bytes for the given `LibraryFormat` inside `catch_unwind` for
/// defense-in-depth. `LibraryFormat::Email` is handled by `mailbox.rs`.
pub fn parse_library_bytes(
    format: LibraryFormat,
    bytes: &[u8],
    fallback_title: Option<&str>,
) -> LumiResult<ParsedLibraryBook> {
    if bytes.len() > MAX_ARCHIVE_BYTES {
        return Err(quota_exceeded(
            "Library document exceeds 200 MiB maximum size",
        ));
    }

    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match format {
        LibraryFormat::Epub => parse_epub(bytes, fallback_title),
        LibraryFormat::Pdf => parse_pdf(bytes, fallback_title),
        LibraryFormat::Markdown => {
            let text = std::str::from_utf8(bytes)
                .map_err(|_| parse_failed("Markdown document must be valid UTF-8"))?;
            parse_markdown(text, fallback_title)
        }
        LibraryFormat::Email => Err(validation_failed(
            "Email (.eml) documents must be parsed via the mailbox RFC 822 parser",
        )),
    }))
    .unwrap_or_else(|_| Err(parse_failed("Library parser panicked on malformed input")))
}

/// Builds `LibraryDocumentMeta` and the ordered `[ImportLibraryDocument, AttachLibraryChapter...]`
/// command sequence.
///
/// Gate 1 H3 guarantee: `content_html_part` and `plain_text_part` are sliced on exact UTF-8
/// `char_indices` boundaries (`<= ~60 KiB` JSON-escaped per field, serialized event strictly
/// `<= MAX_SINGLE_EVENT_JSON_BYTES = 192 KiB`) so concatenating parts across `0..total_parts` with
/// `""` (empty string) reconstructs both `ch.content_html` and `ch.plain_text` bit-for-bit.
pub fn build_import_commands(
    document_id: &str,
    source_id: Option<String>,
    blob_sha256: Option<String>,
    blob_mime: Option<String>,
    blob_bytes: Option<u64>,
    published_at: i64,
    book: &ParsedLibraryBook,
) -> LumiResult<(LibraryDocumentMeta, Vec<DomainCommand>)> {
    let doc_id = document_id.trim();
    if doc_id.is_empty() {
        return Err(validation_failed("document_id cannot be empty"));
    }
    if book.chapters.is_empty() {
        return Err(validation_failed(
            "Parsed library book must contain at least one chapter",
        ));
    }
    if book.chapters.len() > MAX_CHAPTERS_PER_BOOK {
        return Err(quota_exceeded(format!(
            "Book chapter count exceeds limit ({MAX_CHAPTERS_PER_BOOK})"
        )));
    }

    let total_chapters = book.chapters.len() as u32;
    let linear_chapters = book.chapters.iter().filter(|c| !c.is_nonlinear).count() as u32;
    if linear_chapters == 0 {
        return Err(validation_failed(
            "Parsed library book must contain at least one linear chapter",
        ));
    }

    let clean_title = {
        let t = book.title.trim();
        if t.is_empty() {
            "Untitled Document".to_string()
        } else {
            t.to_string()
        }
    };
    let clean_blob_sha = blob_sha256.and_then(|raw| {
        let t = raw.trim();
        if t.is_empty() {
            None
        } else {
            Some(t.to_ascii_lowercase())
        }
    });
    let revision_id = format!("rev_{}", uuid::Uuid::new_v4().simple());

    let mut toc: Vec<TocEntry> = book
        .toc
        .iter()
        .filter(|entry| entry.chapter_index < total_chapters)
        .take(MAX_TOC_ENTRIES)
        .cloned()
        .collect();

    let make_import_cmd = |toc_slice: &[TocEntry]| DomainCommand::ImportLibraryDocument {
        document_id: doc_id.to_string(),
        source_id: source_id.clone(),
        format: book.format,
        title: clean_title.clone(),
        author: book.author.clone(),
        summary: book.summary.clone(),
        published_at,
        blob_sha256: clean_blob_sha.clone(),
        blob_mime: blob_mime.clone(),
        blob_bytes,
        total_chapters,
        linear_chapters,
        toc: toc_slice.to_vec(),
        language: book.language.clone(),
        isbn: book.isbn.clone(),
        publisher: book.publisher.clone(),
        revision_id: revision_id.clone(),
    };

    // Keep ImportLibraryDocument <= MAX_SINGLE_EVENT_JSON_BYTES by trimming tail TOC if needed.
    let mut import_cmd = make_import_cmd(&toc);
    if serde_json::to_string(&import_cmd)?.len() > MAX_SINGLE_EVENT_JSON_BYTES {
        let empty_cmd = make_import_cmd(&[]);
        if serde_json::to_string(&empty_cmd)?.len() > MAX_SINGLE_EVENT_JSON_BYTES {
            return Err(quota_exceeded(
                "ImportLibraryDocument metadata exceeds 192 KiB event size limit",
            ));
        }
        let mut lo = 0usize;
        let mut hi = toc.len();
        while lo < hi {
            let mid = lo + (hi - lo).div_ceil(2);
            let candidate = make_import_cmd(&toc[..mid]);
            if serde_json::to_string(&candidate)?.len() <= MAX_SINGLE_EVENT_JSON_BYTES {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        toc.truncate(lo);
        import_cmd = make_import_cmd(&toc);
    }

    let meta = LibraryDocumentMeta {
        document_id: doc_id.to_string(),
        format: book.format,
        blob_sha256: clean_blob_sha,
        blob_mime,
        blob_bytes,
        total_chapters,
        linear_chapters,
        toc,
        language: book.language.clone(),
        isbn: book.isbn.clone(),
        publisher: book.publisher.clone(),
        revision_id: revision_id.clone(),
        updated_at: published_at,
    };

    let mut commands = Vec::with_capacity(book.chapters.len() + 1);
    commands.push(import_cmd);

    for ch in &book.chapters {
        if ch.chapter_index >= total_chapters {
            return Err(validation_failed(format!(
                "Chapter index {} out of bounds for total_chapters {total_chapters}",
                ch.chapter_index
            )));
        }
        let expected_char_count = u32::try_from(ch.plain_text.chars().count())
            .map_err(|_| quota_exceeded("Chapter character count exceeds u32 range"))?;
        let expected_sha = if ch.content_sha256.trim().is_empty() {
            chapter_content_sha256(&ch.plain_text)
        } else {
            ch.content_sha256.clone()
        };

        let probe = DomainCommand::AttachLibraryChapter {
            document_id: doc_id.to_string(),
            revision_id: revision_id.clone(),
            chapter_index: ch.chapter_index,
            part_index: 9_999,
            total_parts: 9_999,
            title: ch.title.clone(),
            content_html_part: String::new(),
            plain_text_part: String::new(),
            is_nonlinear: ch.is_nonlinear,
            source_href: ch.source_href.clone(),
            chapter_key: Some(ch.chapter_key.clone()),
            expected_chapter_sha256: Some(expected_sha.clone()),
            expected_char_count: Some(expected_char_count),
        };
        let base_overhead = serde_json::to_string(&probe)?.len();
        if base_overhead + 128 >= MAX_SINGLE_EVENT_JSON_BYTES {
            return Err(quota_exceeded(
                "AttachLibraryChapter metadata exceeds 192 KiB event size limit",
            ));
        }

        let combined_budget = MAX_SINGLE_EVENT_JSON_BYTES - base_overhead;
        let per_field_cap = (combined_budget / 2).min(TARGET_PART_SLICE_BYTES);
        let parts = slice_chapter_parts(
            &ch.content_html,
            &ch.plain_text,
            combined_budget,
            per_field_cap,
        )?;
        let total_parts = parts.len() as u32;

        for (part_idx, (html_part, plain_part)) in parts.into_iter().enumerate() {
            let cmd = DomainCommand::AttachLibraryChapter {
                document_id: doc_id.to_string(),
                revision_id: revision_id.clone(),
                chapter_index: ch.chapter_index,
                part_index: part_idx as u32,
                total_parts,
                title: ch.title.clone(),
                content_html_part: html_part.to_string(),
                plain_text_part: plain_part.to_string(),
                is_nonlinear: ch.is_nonlinear,
                source_href: ch.source_href.clone(),
                chapter_key: Some(ch.chapter_key.clone()),
                expected_chapter_sha256: Some(expected_sha.clone()),
                expected_char_count: Some(expected_char_count),
            };
            if serde_json::to_string(&cmd)?.len() > MAX_SINGLE_EVENT_JSON_BYTES {
                return Err(quota_exceeded(
                    "Serialized AttachLibraryChapter event exceeds 192 KiB limit",
                ));
            }
            commands.push(cmd);
        }
    }

    Ok((meta, commands))
}

fn slice_chapter_parts<'a>(
    html: &'a str,
    plain: &'a str,
    combined_budget: usize,
    per_field_cap: usize,
) -> LumiResult<Vec<(&'a str, &'a str)>> {
    if html.is_empty() && plain.is_empty() {
        return Ok(vec![("", "")]);
    }

    let mut html_rem = html;
    let mut plain_rem = plain;
    let mut parts: Vec<(&'a str, &'a str)> = Vec::new();
    let single_field_cap = combined_budget.min(TARGET_PART_SLICE_BYTES);

    while !html_rem.is_empty() || !plain_rem.is_empty() {
        if parts.len() >= MAX_PARTS_PER_CHAPTER {
            return Err(quota_exceeded(format!(
                "Chapter exceeds maximum part count ({MAX_PARTS_PER_CHAPTER})"
            )));
        }
        let (html_cap, plain_cap) = match (html_rem.is_empty(), plain_rem.is_empty()) {
            (false, false) => (per_field_cap, per_field_cap),
            (false, true) => (single_field_cap, 0),
            (true, false) => (0, single_field_cap),
            (true, true) => break,
        };

        let html_slice = if html_cap > 0 {
            take_utf8_json_bounded_slice(html_rem, html_cap, true)
        } else {
            ""
        };
        let plain_slice = if plain_cap > 0 {
            take_utf8_json_bounded_slice(plain_rem, plain_cap, false)
        } else {
            ""
        };

        if html_slice.is_empty() && plain_slice.is_empty() {
            return Err(quota_exceeded(
                "Unable to fit chapter character within single-event JSON budget",
            ));
        }
        html_rem = &html_rem[html_slice.len()..];
        plain_rem = &plain_rem[plain_slice.len()..];
        parts.push((html_slice, plain_slice));
    }

    Ok(parts)
}

fn take_utf8_json_bounded_slice(
    s: &str,
    max_json_bytes: usize,
    prefer_html_boundary: bool,
) -> &str {
    if s.is_empty() || max_json_bytes == 0 {
        return "";
    }
    let min_preferred = max_json_bytes / 2;
    let mut escaped_len = 0usize;
    let mut end = 0usize;
    let mut best_break: Option<usize> = None;

    for (idx, ch) in s.char_indices() {
        let ch_escaped = json_char_escaped_len(ch);
        if escaped_len + ch_escaped > max_json_bytes {
            let cut = best_break.unwrap_or(end);
            return &s[..cut];
        }
        escaped_len += ch_escaped;
        end = idx + ch.len_utf8();

        if escaped_len >= min_preferred {
            if prefer_html_boundary {
                if ch == '>' {
                    best_break = Some(end);
                }
            } else if ch == '\n' && (s[..end].ends_with("\n\n") || best_break.is_none()) {
                best_break = Some(end);
            }
        }
    }

    s
}

fn json_char_escaped_len(ch: char) -> usize {
    match ch {
        '"' | '\\' | '\x08' | '\x0C' | '\n' | '\r' | '\t' => 2,
        c if (c as u32) < 0x20 => 6,
        c => c.len_utf8(),
    }
}

pub fn default_mime_for_format(format: LibraryFormat) -> &'static str {
    match format {
        LibraryFormat::Epub => "application/epub+zip",
        LibraryFormat::Pdf => "application/pdf",
        LibraryFormat::Markdown => "text/markdown",
        LibraryFormat::Email => "message/rfc822",
    }
}

fn decode_flexible_base64_payload(raw: &str) -> LumiResult<Vec<u8>> {
    let trimmed = raw.trim();
    let payload = if let Some((_, after_comma)) = trimmed.split_once(";base64,") {
        if trimmed[..trimmed.find(";base64,").unwrap_or(0)].starts_with("data:") {
            after_comma
        } else {
            trimmed
        }
    } else {
        trimmed
    };

    let compact: Vec<u8> = payload
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if compact.is_empty() {
        return Err(validation_failed("Base64 library file payload is empty"));
    }
    if compact.len() > (MAX_ARCHIVE_BYTES / 3) * 4 + 16 {
        return Err(quota_exceeded(
            "Library document exceeds 200 MiB maximum size",
        ));
    }

    BASE64_STANDARD
        .decode(&compact)
        .or_else(|_| BASE64_NO_PAD.decode(&compact))
        .map_err(|_| validation_failed("Invalid Base64 payload for library file"))
}

fn filename_stem_title(filename: &str) -> Option<String> {
    let base = filename
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(filename)
        .trim();
    if base.is_empty() {
        return None;
    }
    let stem = match base.rsplit_once('.') {
        Some((s, _)) if !s.trim().is_empty() => s.trim(),
        _ => base,
    };
    let clean = normalize_plain_text(stem);
    if clean.is_empty() {
        None
    } else {
        Some(clean)
    }
}

/// Unified One-Core bookshelf & `.eml` import workflow shared across `lumid`, `apps/desktop`, and
/// `lumi-cli`.
///
/// - Accepts either a pre-uploaded tenant CAS `blob_sha256` or inline `data_base64` (automatically
///   persisting inline uploads into `cas` so every bookshelf document has a verified content-addressed
///   blob).
/// - Auto-detects `Epub`, `Pdf`, `Markdown`, or `Email` (`.eml`), applies hardened parsers &
///   sanitizers, slices multi-part chapters under the 192 KiB event ceiling, and commits all events
///   atomically in a single `BEGIN IMMEDIATE` transaction.
pub fn import_library_file(
    store: &UserStore,
    cas: &CasBlobStore,
    req: &ImportLibraryFileRequest,
) -> LumiResult<ImportLibraryFileResponse> {
    let filename = req.filename.trim();
    let requested_sha = req
        .blob_sha256
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let inline_b64 = req
        .data_base64
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let (bytes, format, effective_mime, blob_sha256) = match (requested_sha, inline_b64) {
        (Some(raw_sha), Some(raw_b64)) => {
            let expected_sha = crate::blobs::validate_sha256_hex(raw_sha)?;
            let decoded = decode_flexible_base64_payload(raw_b64)?;
            if decoded.is_empty() {
                return Err(validation_failed("Library file payload cannot be empty"));
            }
            if decoded.len() > MAX_ARCHIVE_BYTES {
                return Err(quota_exceeded(
                    "Library document exceeds 200 MiB maximum size",
                ));
            }
            let actual_sha = hex::encode(Sha256::digest(&decoded));
            if actual_sha != expected_sha {
                return Err(validation_failed(format!(
                    "Library payload SHA-256 mismatch: expected {expected_sha}, got {actual_sha}"
                )));
            }
            let fmt = detect_library_format(filename, req.mime.as_deref(), &decoded)?;
            let mime = req
                .mime
                .as_deref()
                .map(str::trim)
                .filter(|m| !m.is_empty())
                .unwrap_or_else(|| default_mime_for_format(fmt))
                .to_string();
            let stored = cas.put_verified_bytes(store, &decoded, &mime)?;
            (decoded, fmt, mime, stored.sha256)
        }
        (Some(raw_sha), None) => {
            let valid_sha = crate::blobs::validate_sha256_hex(raw_sha)?;
            let blob_bytes = cas.read_local_blob_bytes(store, &valid_sha)?;
            if blob_bytes.is_empty() {
                return Err(validation_failed("Referenced CAS blob is empty"));
            }
            if blob_bytes.len() > MAX_ARCHIVE_BYTES {
                return Err(quota_exceeded(
                    "Library document exceeds 200 MiB maximum size",
                ));
            }
            let fmt = detect_library_format(filename, req.mime.as_deref(), &blob_bytes)?;
            let mime = req
                .mime
                .as_deref()
                .map(str::trim)
                .filter(|m| !m.is_empty())
                .unwrap_or_else(|| default_mime_for_format(fmt))
                .to_string();
            (blob_bytes, fmt, mime, valid_sha)
        }
        (None, Some(raw_b64)) => {
            let decoded = decode_flexible_base64_payload(raw_b64)?;
            if decoded.is_empty() {
                return Err(validation_failed("Library file payload cannot be empty"));
            }
            if decoded.len() > MAX_ARCHIVE_BYTES {
                return Err(quota_exceeded(
                    "Library document exceeds 200 MiB maximum size",
                ));
            }
            let fmt = detect_library_format(filename, req.mime.as_deref(), &decoded)?;
            let mime = req
                .mime
                .as_deref()
                .map(str::trim)
                .filter(|m| !m.is_empty())
                .unwrap_or_else(|| default_mime_for_format(fmt))
                .to_string();
            let stored = cas.put_verified_bytes(store, &decoded, &mime)?;
            (decoded, fmt, mime, stored.sha256)
        }
        (None, None) => {
            return Err(validation_failed(
                "Either blob_sha256 or data_base64 must be provided to import a library file",
            ));
        }
    };

    let blob_bytes = bytes.len() as u64;
    let title_override = req
        .title_override
        .as_deref()
        .map(normalize_plain_text)
        .filter(|s| !s.is_empty());
    let author_override = req
        .author_override
        .as_deref()
        .map(normalize_plain_text)
        .filter(|s| !s.is_empty());
    let stem_title = filename_stem_title(filename);

    let mut all_commands: Vec<DomainCommand> = Vec::new();
    let source_id = if let Some(folder) = req
        .folder
        .as_deref()
        .map(str::trim)
        .filter(|f| !f.is_empty())
    {
        let folder_basis = format!("lumi:bookshelf:{}:{folder}", format.as_str());
        let folder_hash = &hex::encode(Sha256::digest(folder_basis.as_bytes()))[..16];
        let src_id = format!("src_lib_{folder_hash}");
        let sub_id = format!("sub_lib_{folder_hash}");
        let src_kind = if format == LibraryFormat::Email {
            SourceKind::Newsletter
        } else {
            SourceKind::Book
        };
        all_commands.push(DomainCommand::UpsertSource {
            id: src_id.clone(),
            kind: src_kind,
            title: folder.to_string(),
            site_url: None,
            feed_url: None,
        });
        all_commands.push(DomainCommand::UpsertSubscription {
            id: sub_id,
            source_id: src_id.clone(),
            folder: folder.to_string(),
            title_override: None,
            view_mode: ViewMode::Article,
            is_muted: false,
            is_paused: true,
            sort_order: 0,
        });
        Some(src_id)
    } else {
        None
    };

    let (meta, import_commands) = if format == LibraryFormat::Email {
        let mut parsed = parse_rfc822_eml(&bytes)?;
        if let Some(t) = title_override {
            parsed.subject = t;
        }
        if let Some(a) = author_override {
            parsed.from_author = Some(a);
        }
        if parsed.published_at.is_none() || parsed.published_at == Some(0) {
            parsed.published_at = Some(crate::db::now_ms());
        }
        let opts = NewsletterImportOptions {
            source_id,
            blob_sha256: Some(blob_sha256.clone()),
            blob_mime: Some(effective_mime),
            blob_bytes: Some(blob_bytes),
            revision_id: None,
            language: None,
        };
        build_newsletter_import_batch(&parsed, &opts)?
    } else {
        let fallback_title = title_override.as_deref().or(stem_title.as_deref());
        let mut book = parse_library_bytes(format, &bytes, fallback_title)?;
        if let Some(t) = title_override {
            book.title = t;
        }
        if let Some(a) = author_override {
            book.author = Some(a);
        }
        let doc_id = format!("doc_lib_{}", &blob_sha256[..24]);
        let published_at = crate::db::now_ms();
        build_import_commands(
            &doc_id,
            source_id,
            Some(blob_sha256.clone()),
            Some(effective_mime),
            Some(blob_bytes),
            published_at,
            &book,
        )?
    };

    all_commands.extend(import_commands);
    let batch = store.commit_events(EventActor::User, &all_commands)?;

    let document = store.get_document(&meta.document_id)?.ok_or_else(|| {
        LumiError::new(
            ErrorCode::Internal,
            "Imported library document missing after projection commit",
        )
    })?;
    let persisted_meta = store
        .get_library_document_meta(&meta.document_id)?
        .unwrap_or(meta);

    Ok(ImportLibraryFileResponse {
        chapters_count: persisted_meta.total_chapters,
        document,
        meta: persisted_meta,
        blob_sha256: Some(blob_sha256),
        head_seq: batch.head_seq,
    })
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use lopdf::content::{Content, Operation};
    use lopdf::{Dictionary, Document, Object, Stream};
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    use super::*;

    const TINY_1X1_PNG: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F,
        0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];

    fn build_zip(entries: &[(&str, &[u8], CompressionMethod)]) -> Vec<u8> {
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut writer = ZipWriter::new(&mut cursor);
            for &(name, data, method) in entries {
                let opts = SimpleFileOptions::default().compression_method(method);
                writer.start_file(name, opts).unwrap();
                writer.write_all(data).unwrap();
            }
            writer.finish().unwrap();
        }
        cursor.into_inner()
    }

    fn replace_bytes_same_len(buf: &mut [u8], from: &[u8], to: &[u8]) -> usize {
        assert_eq!(from.len(), to.len());
        let mut count = 0usize;
        let mut i = 0usize;
        while i + from.len() <= buf.len() {
            if &buf[i..i + from.len()] == from {
                buf[i..i + from.len()].copy_from_slice(to);
                count += 1;
                i += from.len();
            } else {
                i += 1;
            }
        }
        count
    }

    fn sample_epub2_container() -> &'static [u8] {
        br#"<?xml version="1.0" encoding="UTF-8"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>"#
    }

    fn build_minimal_epub2(
        ch1_xhtml: &[u8],
        extra_entries: &[(&str, &[u8], CompressionMethod)],
    ) -> Vec<u8> {
        let opf = br#"<?xml version="1.0" encoding="UTF-8"?>
<package xmlns="http://www.idpf.org/2007/opf" unique-identifier="bookid" version="2.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:opf="http://www.idpf.org/2007/opf">
    <dc:title>Deep Systems Reading</dc:title>
    <dc:creator>Ada Lovelace</dc:creator>
    <dc:language>en</dc:language>
    <dc:publisher>Lumi Press</dc:publisher>
    <dc:description>A classic guide to careful reading&mdash;and security.</dc:description>
    <dc:identifier id="bookid" opf:scheme="ISBN">978-0-13-110362-7</dc:identifier>
  </metadata>
  <manifest>
    <item id="ncx" href="toc.ncx" media-type="application/x-dtbncx+xml"/>
    <item id="fn" href="notes.xhtml" media-type="application/xhtml+xml"/>
    <item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>
    <item id="ch2" href="ch2.xhtml" media-type="application/xhtml+xml"/>
    <item id="dot" href="images/dot.png" media-type="image/png"/>
  </manifest>
  <spine toc="ncx">
    <itemref idref="fn" linear="no"/>
    <itemref idref="ch1"/>
    <itemref idref="ch2" linear="yes"/>
  </spine>
</package>"#;

        let ncx = br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE ncx PUBLIC "-//NISO//DTD ncx 2005-1//EN" "http://www.daisy.org/z3986/2005/ncx-2005-1.dtd">
<ncx xmlns="http://www.daisy.org/z3986/2005/ncx/" version="2005-1">
  <navMap>
    <navPoint id="np1" playOrder="1">
      <navLabel><text>Chapter One: Origins</text></navLabel>
      <content src="ch1.xhtml"/>
    </navPoint>
    <navPoint id="np2" playOrder="2">
      <navLabel><text>Chapter Two: Practice</text></navLabel>
      <content src="ch2.xhtml"/>
    </navPoint>
  </navMap>
</ncx>"#;

        let ch2 = br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE html PUBLIC "-//W3C//DTD XHTML 1.1//EN" "http://www.w3.org/TR/xhtml11/DTD/xhtml11.dtd">
<html xmlns="http://www.w3.org/1999/xhtml">
  <head><title>Chapter Two</title></head>
  <body>
    <h1 id="ch2_top">Chapter Two: Practice</h1>
    <p>Second chapter body &ldquo;quoted&rdquo;&hellip; &copy; 2026</p>
  </body>
</html>"#;

        let notes = br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE html PUBLIC "-//W3C//DTD XHTML 1.1//EN" "http://www.w3.org/TR/xhtml11/DTD/xhtml11.dtd">
<html xmlns="http://www.w3.org/1999/xhtml">
  <head><title>Footnotes</title></head>
  <body>
    <aside id="fn1"><p>Footnote detail about the analytical engine.</p></aside>
  </body>
</html>"#;

        let mut all: Vec<(&str, &[u8], CompressionMethod)> = vec![
            (
                "mimetype",
                b"application/epub+zip",
                CompressionMethod::Stored,
            ),
            (
                "META-INF/container.xml",
                sample_epub2_container(),
                CompressionMethod::Deflated,
            ),
            ("OEBPS/content.opf", opf, CompressionMethod::Deflated),
            ("OEBPS/toc.ncx", ncx, CompressionMethod::Deflated),
            ("OEBPS/ch1.xhtml", ch1_xhtml, CompressionMethod::Deflated),
            ("OEBPS/ch2.xhtml", ch2, CompressionMethod::Deflated),
            ("OEBPS/notes.xhtml", notes, CompressionMethod::Deflated),
            (
                "OEBPS/images/dot.png",
                TINY_1X1_PNG,
                CompressionMethod::Stored,
            ),
        ];
        all.extend_from_slice(extra_entries);
        build_zip(&all)
    }

    #[test]
    fn parses_epub2_with_doctype_entities_and_nonlinear_footnotes() {
        let ch1 = br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE html PUBLIC "-//W3C//DTD XHTML 1.1//EN" "http://www.w3.org/TR/xhtml11/DTD/xhtml11.dtd">
<html xmlns="http://www.w3.org/1999/xhtml">
  <head>
    <title>Chapter One</title>
    <link rel="stylesheet" href="../api/v1/secret.css"/>
    <script>alert('xss')</script>
  </head>
  <body>
    <h1 id="intro">Chapter One</h1>
    <p onclick="steal()" style="background:url(/api/v1/cookie)">Hello&nbsp;world&mdash;read <a href="notes.xhtml#fn1">note 1</a> and <a href="ch2.xhtml">next</a>.</p>
    <img src="images/dot.png" alt="dot"/>
    <img src="../api/v1/admin/users" alt="leak"/>
    <img src="/api/v1/auth/me" alt="root-leak"/>
    <img src="https://tracker.evil.example/pixel.gif" alt="pixel"/>
    <img src="data:image/svg+xml;base64,PHN2Zy8+" alt="svg-xss"/>
    <a href="javascript:alert(1)">bad link</a>
    <a href="https://example.org/docs">good link</a>
    <svg><script>boom()</script></svg>
  </body>
</html>"#;

        let epub_bytes = build_minimal_epub2(ch1, &[]);
        let book = parse_epub(&epub_bytes, None).unwrap();

        assert_eq!(book.format, LibraryFormat::Epub);
        assert_eq!(book.title, "Deep Systems Reading");
        assert_eq!(book.author.as_deref(), Some("Ada Lovelace"));
        assert_eq!(book.language.as_deref(), Some("en"));
        assert_eq!(book.publisher.as_deref(), Some("Lumi Press"));
        assert_eq!(book.isbn.as_deref(), Some("978-0-13-110362-7"));
        assert!(book.summary.contains('\u{2014}'));

        // Linear items come first (0..2), nonlinear footnote is placed last (index 2).
        assert_eq!(book.chapters.len(), 3);
        assert!(!book.chapters[0].is_nonlinear);
        assert!(!book.chapters[1].is_nonlinear);
        assert!(book.chapters[2].is_nonlinear);
        assert_eq!(book.chapters[0].chapter_index, 0);
        assert_eq!(book.chapters[1].chapter_index, 1);
        assert_eq!(book.chapters[2].chapter_index, 2);

        let c0 = &book.chapters[0];
        assert!(c0.plain_text.contains("Hello world\u{2014}read note 1"));
        assert!(c0.content_html.contains("data:image/png;base64,"));
        assert!(c0.content_html.contains("id=\"intro\""));
        assert!(c0
            .content_html
            .contains("href=\"#fn1\" data-lumi-chapter=\"2\""));
        assert!(c0
            .content_html
            .contains("href=\"#lumi-ch-1\" data-lumi-chapter=\"1\""));
        assert!(c0.content_html.contains("rel=\"noopener noreferrer\""));

        // Gate 1 H9: All dangerous tags, handlers, external and relative subresources stripped.
        assert!(!c0.content_html.contains("<script"));
        assert!(!c0.content_html.contains("alert("));
        assert!(!c0.content_html.contains("onclick"));
        assert!(!c0.content_html.contains("style="));
        assert!(!c0.content_html.contains("/api/v1/"));
        assert!(!c0.content_html.contains("tracker.evil.example"));
        assert!(!c0.content_html.contains("svg+xml"));
        assert!(!c0.content_html.contains("<svg"));
        assert!(!c0.content_html.contains("javascript:"));

        // Footnote ID preserved on nonlinear chapter.
        assert!(book.chapters[2].content_html.contains("id=\"fn1\""));

        // NCX TOC resolved to linear chapter indices.
        assert_eq!(book.toc.len(), 2);
        assert_eq!(book.toc[0].chapter_index, 0);
        assert_eq!(book.toc[1].chapter_index, 1);
    }

    #[test]
    fn parses_epub3_nav_toc() {
        let opf = br#"<?xml version="1.0" encoding="UTF-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="uid">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>EPUB 3 Book</dc:title>
  </metadata>
  <manifest>
    <item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
    <item id="c1" href="c1.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
  <spine>
    <itemref idref="c1"/>
  </spine>
</package>"#;

        let nav = br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE html>
<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops">
  <body>
    <nav epub:type="toc">
      <ol>
        <li>
          <a href="c1.xhtml">Part One</a>
          <ol>
            <li><a href="c1.xhtml#sub1">Subsection 1.1</a></li>
          </ol>
        </li>
      </ol>
    </nav>
  </body>
</html>"#;

        let c1 = br#"<!DOCTYPE html><html><body><p id="sub1">Content.</p></body></html>"#;

        let bytes = build_zip(&[
            (
                "mimetype",
                b"application/epub+zip",
                CompressionMethod::Stored,
            ),
            (
                "META-INF/container.xml",
                sample_epub2_container(),
                CompressionMethod::Deflated,
            ),
            ("OEBPS/content.opf", opf, CompressionMethod::Deflated),
            ("OEBPS/nav.xhtml", nav, CompressionMethod::Deflated),
            ("OEBPS/c1.xhtml", c1, CompressionMethod::Deflated),
        ]);

        let book = parse_epub(&bytes, None).unwrap();
        assert_eq!(book.toc.len(), 2);
        assert_eq!(book.toc[0].title, "Part One");
        assert_eq!(book.toc[0].level, 1);
        assert_eq!(book.toc[1].title, "Subsection 1.1");
        assert_eq!(book.toc[1].level, 2);
        assert_eq!(book.toc[1].chapter_index, 0);
        assert_eq!(book.chapters[0].title, "Part One");
    }

    #[test]
    fn rejects_epub_xxe_entity_and_internal_dtd_subset() {
        let xxe_ch1 = br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE html [
  <!ENTITY xxe SYSTEM "file:///etc/passwd">
]>
<html><body><p>&xxe;</p></body></html>"#;

        let epub_bytes = build_minimal_epub2(xxe_ch1, &[]);
        let err = parse_epub(&epub_bytes, None).unwrap_err();
        assert_eq!(err.code(), ErrorCode::ParseFailed);

        let standalone = r#"<!ENTITY xxe SYSTEM "file:///etc/passwd"><root/>"#;
        assert_eq!(
            reject_dangerous_xml_dtd(standalone).unwrap_err().code(),
            ErrorCode::ParseFailed
        );

        let subset_only = r#"<!DOCTYPE html [ <!ELEMENT p ANY> ]><html/>"#;
        assert_eq!(
            reject_dangerous_xml_dtd(subset_only).unwrap_err().code(),
            ErrorCode::ParseFailed
        );

        let safe_epub2 = concat!(
            r#"<!DOCTYPE html PUBLIC "-//W3C//DTD XHTML 1.1//EN" "#,
            r#""http://www.w3.org/TR/xhtml11/DTD/xhtml11.dtd"><html/>"#
        );
        assert!(reject_dangerous_xml_dtd(safe_epub2).is_ok());
    }

    #[test]
    fn rejects_epub_path_traversal_duplicate_and_case_collision() {
        let safe_ch1 = b"<html><body><p>Hello</p></body></html>";

        // 1. Path traversal `../etc/passwd`
        let mut traversal_zip = build_minimal_epub2(
            safe_ch1,
            &[("aa/etc/passwd", b"root:x:0:0:", CompressionMethod::Stored)],
        );
        let patched =
            replace_bytes_same_len(&mut traversal_zip, b"aa/etc/passwd", b"../etc/passwd");
        assert!(patched >= 2);
        assert_eq!(
            parse_epub(&traversal_zip, None).unwrap_err().code(),
            ErrorCode::ParseFailed
        );

        // 2. Duplicate exact ZIP entry
        let mut dup_zip = build_minimal_epub2(
            safe_ch1,
            &[
                ("OEBPS/dup1.txt", b"one", CompressionMethod::Stored),
                ("OEBPS/dup2.txt", b"two", CompressionMethod::Stored),
            ],
        );
        let patched_dup =
            replace_bytes_same_len(&mut dup_zip, b"OEBPS/dup2.txt", b"OEBPS/dup1.txt");
        assert!(patched_dup >= 2);
        assert_eq!(
            parse_epub(&dup_zip, None).unwrap_err().code(),
            ErrorCode::ParseFailed
        );

        // 3. ASCII case-colliding ZIP entry
        let case_zip = build_minimal_epub2(
            safe_ch1,
            &[
                ("OEBPS/Extra.txt", b"a", CompressionMethod::Stored),
                ("OEBPS/extra.txt", b"b", CompressionMethod::Stored),
            ],
        );
        assert_eq!(
            parse_epub(&case_zip, None).unwrap_err().code(),
            ErrorCode::ParseFailed
        );
    }

    #[test]
    fn rejects_epub_zip_bomb_over_100_to_1_ratio() {
        let bomb_body = format!(
            "<html><body><p>{}</p></body></html>",
            "A".repeat(256 * 1024)
        );
        let bomb_epub = build_minimal_epub2(bomb_body.as_bytes(), &[]);
        let err = parse_epub(&bomb_epub, None).unwrap_err();
        assert_eq!(err.code(), ErrorCode::QuotaExceeded);
    }

    fn build_test_pdf_with_dangerous_actions() -> Vec<u8> {
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();

        let mut font_dict = Dictionary::new();
        font_dict.set("Type", Object::Name(b"Font".to_vec()));
        font_dict.set("Subtype", Object::Name(b"Type1".to_vec()));
        font_dict.set("BaseFont", Object::Name(b"Helvetica".to_vec()));
        font_dict.set("Encoding", Object::Name(b"WinAnsiEncoding".to_vec()));
        let font_id = doc.add_object(Object::Dictionary(font_dict));

        let mut font_map = Dictionary::new();
        font_map.set("F1", Object::Reference(font_id));
        let mut resources = Dictionary::new();
        resources.set("Font", Object::Dictionary(font_map));
        let resources_id = doc.add_object(Object::Dictionary(resources));

        let make_page = |doc: &mut Document, text: &str| -> ObjectId {
            let content = Content {
                operations: vec![
                    Operation::new("BT", vec![]),
                    Operation::new(
                        "Tf",
                        vec![Object::Name(b"F1".to_vec()), Object::Integer(12)],
                    ),
                    Operation::new("Td", vec![Object::Integer(50), Object::Integer(700)]),
                    Operation::new("Tj", vec![Object::string_literal(text)]),
                    Operation::new("ET", vec![]),
                ],
            };
            let stream = Stream::new(Dictionary::new(), content.encode().unwrap());
            let content_id = doc.add_object(Object::Stream(stream));

            let mut page = Dictionary::new();
            page.set("Type", Object::Name(b"Page".to_vec()));
            page.set("Parent", Object::Reference(pages_id));
            page.set(
                "MediaBox",
                Object::Array(vec![
                    Object::Integer(0),
                    Object::Integer(0),
                    Object::Integer(612),
                    Object::Integer(792),
                ]),
            );
            page.set("Resources", Object::Reference(resources_id));
            page.set("Contents", Object::Reference(content_id));
            doc.add_object(Object::Dictionary(page))
        };

        let p1_id = make_page(&mut doc, "First PDF page content.");
        let p2_id = make_page(&mut doc, "Second PDF page content.");

        let mut pages = Dictionary::new();
        pages.set("Type", Object::Name(b"Pages".to_vec()));
        pages.set(
            "Kids",
            Object::Array(vec![Object::Reference(p1_id), Object::Reference(p2_id)]),
        );
        pages.set("Count", Object::Integer(2));
        doc.objects.insert(pages_id, Object::Dictionary(pages));

        let mut js_action = Dictionary::new();
        js_action.set("S", Object::Name(b"JavaScript".to_vec()));
        js_action.set("JS", Object::string_literal("app.alert('pwned')"));
        let js_action_id = doc.add_object(Object::Dictionary(js_action));

        let mut outline_item2 = Dictionary::new();
        outline_item2.set("Title", Object::string_literal("Section Two"));
        outline_item2.set(
            "Dest",
            Object::Array(vec![
                Object::Reference(p2_id),
                Object::Name(b"Fit".to_vec()),
            ]),
        );
        let o2_id = doc.add_object(Object::Dictionary(outline_item2));

        let mut outline_item1 = Dictionary::new();
        outline_item1.set("Title", Object::string_literal("Section One"));
        outline_item1.set("Next", Object::Reference(o2_id));
        outline_item1.set(
            "Dest",
            Object::Array(vec![
                Object::Reference(p1_id),
                Object::Name(b"Fit".to_vec()),
            ]),
        );
        let o1_id = doc.add_object(Object::Dictionary(outline_item1));

        let mut outlines = Dictionary::new();
        outlines.set("Type", Object::Name(b"Outlines".to_vec()));
        outlines.set("First", Object::Reference(o1_id));
        outlines.set("Last", Object::Reference(o2_id));
        let outlines_id = doc.add_object(Object::Dictionary(outlines));

        let mut catalog = Dictionary::new();
        catalog.set("Type", Object::Name(b"Catalog".to_vec()));
        catalog.set("Pages", Object::Reference(pages_id));
        catalog.set("Outlines", Object::Reference(outlines_id));
        catalog.set("OpenAction", Object::Reference(js_action_id));
        let catalog_id = doc.add_object(Object::Dictionary(catalog));

        let mut info = Dictionary::new();
        info.set("Title", Object::string_literal("Security Whitepaper"));
        info.set("Author", Object::string_literal("Grace Hopper"));
        let info_id = doc.add_object(Object::Dictionary(info));

        doc.trailer.set("Root", Object::Reference(catalog_id));
        doc.trailer.set("Info", Object::Reference(info_id));

        let mut out = Vec::new();
        doc.save_to(&mut out).unwrap();
        out
    }

    #[test]
    fn parses_multipage_pdf_and_strips_dangerous_actions() {
        let pdf_bytes = build_test_pdf_with_dangerous_actions();
        let book = parse_pdf(&pdf_bytes, None).unwrap();

        assert_eq!(book.format, LibraryFormat::Pdf);
        assert_eq!(book.title, "Security Whitepaper");
        assert_eq!(book.author.as_deref(), Some("Grace Hopper"));
        assert_eq!(book.stripped_dangerous_actions, 2); // /OpenAction + /JS
        assert_eq!(book.chapters.len(), 2);
        assert_eq!(book.chapters[0].chapter_index, 0);
        assert_eq!(book.chapters[1].chapter_index, 1);
        assert!(book.chapters[0]
            .plain_text
            .contains("First PDF page content."));
        assert!(book.chapters[1]
            .plain_text
            .contains("Second PDF page content."));
        assert_eq!(book.toc.len(), 2);
        assert_eq!(book.toc[0].title, "Section One");
        assert_eq!(book.toc[0].chapter_index, 0);
        assert_eq!(book.toc[1].title, "Section Two");
        assert_eq!(book.toc[1].chapter_index, 1);
    }

    #[test]
    fn rejects_pdf_with_excessive_nesting_depth_in_prescan() {
        let mut array_bomb = b"%PDF-1.7\n1 0 obj\n".to_vec();
        array_bomb.extend_from_slice(&[b'['; 70]);
        array_bomb.extend_from_slice(&[b']'; 70]);
        array_bomb.extend_from_slice(b"\nendobj\n%%EOF");
        assert_eq!(
            parse_pdf(&array_bomb, None).unwrap_err().code(),
            ErrorCode::ParseFailed
        );

        let mut dict_bomb = b"%PDF-1.7\n1 0 obj\n".to_vec();
        for _ in 0..70 {
            dict_bomb.extend_from_slice(b"<<");
        }
        for _ in 0..70 {
            dict_bomb.extend_from_slice(b">>");
        }
        assert_eq!(
            parse_pdf(&dict_bomb, None).unwrap_err().code(),
            ErrorCode::ParseFailed
        );

        let mut paren_bomb = b"%PDF-1.7\n1 0 obj\n".to_vec();
        paren_bomb.extend_from_slice(&[b'('; 70]);
        paren_bomb.extend_from_slice(&[b')'; 70]);
        assert_eq!(
            parse_pdf(&paren_bomb, None).unwrap_err().code(),
            ErrorCode::ParseFailed
        );

        // Comments and brackets inside literal strings must NOT false-positive.
        let mut safe_brackets = b"%PDF-1.7\n% ".to_vec();
        safe_brackets.extend_from_slice(&[b'['; 100]);
        safe_brackets.extend_from_slice(b"\n1 0 obj (");
        safe_brackets.extend_from_slice(&[b'['; 100]);
        safe_brackets.extend_from_slice(b") endobj\n");
        assert!(prescan_pdf_nesting_depth(&safe_brackets).is_ok());
    }

    #[test]
    fn validates_zip_paths_and_deep_html_safely() {
        for bad in [
            "../etc/passwd",
            "OEBPS/../../secret",
            "/etc/passwd",
            "OEBPS\\ch1.xhtml",
            "OEBPS/a\0b.xhtml",
            "C:evil.xhtml",
            "",
        ] {
            assert_eq!(
                validate_and_normalize_zip_path(bad, false)
                    .unwrap_err()
                    .code(),
                ErrorCode::ParseFailed,
                "Expected path {bad:?} to be rejected"
            );
        }

        // Deeply nested HTML beyond MAX_DOM_DEPTH must flatten without stack overflow.
        let mut deep_html = String::new();
        for _ in 0..200 {
            deep_html.push_str("<div>");
        }
        deep_html.push_str("Deep leaf text");
        for _ in 0..200 {
            deep_html.push_str("</div>");
        }
        let sanitized = sanitize_book_chapter_html(&deep_html, 0, None, None, None);
        assert_eq!(sanitized.plain_text, "Deep leaf text");
        assert!(sanitized.content_html.matches("<div>").count() <= MAX_DOM_DEPTH);
    }

    #[test]
    fn splits_markdown_by_h1_ignoring_fenced_code_and_sanitizes_html() {
        let md = r#"# Chapter Alpha

Intro paragraph with **bold** text.

```rust
# not_a_chapter_heading
fn main() {
    println!("hi");
}
```

~~~sh
# also not a heading
echo ok
~~~

## Sub Alpha

<script>alert('xss')</script>
<img src="../api/v1/admin/users" alt="bad"/>

# Chapter Beta

### Deep Beta

Final paragraph.
"#;

        let book = parse_markdown(md, Some("My Handbook")).unwrap();
        assert_eq!(book.format, LibraryFormat::Markdown);
        assert_eq!(book.title, "My Handbook");
        assert_eq!(book.chapters.len(), 2);
        assert_eq!(book.chapters[0].title, "Chapter Alpha");
        assert_eq!(book.chapters[1].title, "Chapter Beta");
        assert!(book.chapters[0]
            .plain_text
            .contains("# not_a_chapter_heading"));
        assert!(book.chapters[0].plain_text.contains("# also not a heading"));
        assert!(!book.chapters[0].content_html.contains("<script"));
        assert!(!book.chapters[0].content_html.contains("/api/v1/"));
        assert!(book
            .toc
            .iter()
            .any(|t| t.title == "Sub Alpha" && t.level == 2));
        assert!(book
            .toc
            .iter()
            .any(|t| t.title == "Deep Beta" && t.level == 3));
    }

    #[test]
    fn builds_exact_empty_string_join_multipart_commands_under_192_kib() {
        let para = "双栖阅读 \"quoted\" line \\ path — 👨‍👩‍👧‍👦 verification block.\n\n";
        let mut big_md = String::from("# Giant Chapter\n\n");
        for _ in 0..2_600 {
            big_md.push_str(para);
        }

        let book = parse_markdown(&big_md, Some("Big Book")).unwrap();
        assert_eq!(book.chapters.len(), 1);
        let original = &book.chapters[0];
        assert!(original.plain_text.len() > 140 * 1024);

        let (meta, cmds) = build_import_commands(
            "doc_big_1",
            None,
            None,
            Some("text/markdown".to_string()),
            Some(big_md.len() as u64),
            1_733_600_000_000,
            &book,
        )
        .unwrap();

        assert_eq!(meta.total_chapters, 1);
        assert_eq!(meta.linear_chapters, 1);
        assert!(cmds.len() >= 4); // 1 ImportLibraryDocument + >= 3 AttachLibraryChapter parts

        let mut joined_html = String::new();
        let mut joined_plain = String::new();
        let mut seen_parts = 0u32;
        let mut expected_total = 0u32;

        for cmd in &cmds {
            let encoded = serde_json::to_string(cmd).unwrap();
            assert!(
                encoded.len() <= MAX_SINGLE_EVENT_JSON_BYTES,
                "Event JSON len {} exceeded 192 KiB cap",
                encoded.len()
            );
            if let DomainCommand::AttachLibraryChapter {
                part_index,
                total_parts,
                content_html_part,
                plain_text_part,
                expected_chapter_sha256,
                expected_char_count,
                ..
            } = cmd
            {
                assert_eq!(*part_index, seen_parts);
                expected_total = *total_parts;
                assert_eq!(
                    expected_chapter_sha256.as_deref(),
                    Some(original.content_sha256.as_str())
                );
                assert_eq!(
                    *expected_char_count,
                    Some(original.plain_text.chars().count() as u32)
                );
                joined_html.push_str(content_html_part);
                joined_plain.push_str(plain_text_part);
                seen_parts += 1;
            }
        }

        assert_eq!(seen_parts, expected_total);
        assert!(seen_parts >= 3);
        assert_eq!(joined_plain, original.plain_text);
        assert_eq!(joined_html, original.content_html);
        assert_eq!(
            chapter_content_sha256(&joined_plain),
            original.content_sha256
        );
    }

    #[test]
    fn detects_library_formats_accurately() {
        assert_eq!(
            detect_library_format("paper.bin", None, b"%PDF-1.7\n").unwrap(),
            LibraryFormat::Pdf
        );
        let epub = build_minimal_epub2(b"<html><body><p>ok</p></body></html>", &[]);
        assert_eq!(
            detect_library_format("unknown.bin", None, &epub).unwrap(),
            LibraryFormat::Epub
        );
        assert_eq!(
            detect_library_format(
                "issue.eml",
                Some("message/rfc822"),
                b"From: a@b.com\r\nSubject: News\r\n\r\nBody"
            )
            .unwrap(),
            LibraryFormat::Email
        );
        assert_eq!(
            detect_library_format("notes.md", None, b"# Hello\nWorld").unwrap(),
            LibraryFormat::Markdown
        );
        assert_eq!(
            detect_library_format("blob.bin", None, &[0xFF, 0x00, 0xFE])
                .unwrap_err()
                .code(),
            ErrorCode::ValidationFailed
        );
        assert_eq!(
            parse_library_bytes(LibraryFormat::Email, b"From: a@b.com\r\n\r\nhi", None)
                .unwrap_err()
                .code(),
            ErrorCode::ValidationFailed
        );
    }

    #[test]
    fn handles_image_only_pdf_page_with_minimal_coordinates() {
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let mut page = Dictionary::new();
        page.set("Type", Object::Name(b"Page".to_vec()));
        page.set("Parent", Object::Reference(pages_id));
        page.set(
            "MediaBox",
            Object::Array(vec![
                Object::Integer(0),
                Object::Integer(0),
                Object::Integer(612),
                Object::Integer(792),
            ]),
        );
        let p1_id = doc.add_object(Object::Dictionary(page));

        let mut pages = Dictionary::new();
        pages.set("Type", Object::Name(b"Pages".to_vec()));
        pages.set("Kids", Object::Array(vec![Object::Reference(p1_id)]));
        pages.set("Count", Object::Integer(1));
        doc.objects.insert(pages_id, Object::Dictionary(pages));

        let mut catalog = Dictionary::new();
        catalog.set("Type", Object::Name(b"Catalog".to_vec()));
        catalog.set("Pages", Object::Reference(pages_id));
        let catalog_id = doc.add_object(Object::Dictionary(catalog));
        doc.trailer.set("Root", Object::Reference(catalog_id));

        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();

        let book = parse_pdf(&bytes, Some("Scanned Scan")).unwrap();
        assert_eq!(book.title, "Scanned Scan");
        assert_eq!(book.chapters.len(), 1);
        assert_eq!(book.chapters[0].plain_text, "[Page 1]");
        assert_eq!(book.chapters[0].content_html, "<p>[Page 1]</p>");
        assert_eq!(book.chapters[0].coordinates.block_offsets, vec![0]);
        assert_eq!(book.chapters[0].coordinates.sentence_offsets, vec![0]);
        assert_eq!(book.summary, "[Page 1]");
    }
}
