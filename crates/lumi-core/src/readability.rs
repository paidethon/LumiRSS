use std::collections::HashMap;

use scraper::{ElementRef, Html, Node, Selector};
use url::Url;

use crate::coordinates::{build_coordinates, normalize_plain_text};
use crate::error::{ErrorCode, LumiError, LumiResult};
use crate::models::DocumentCoordinates;

pub const EXTRACTOR_VERSION: u32 = 1;
const MAX_DOM_RENDER_DEPTH: usize = 128;
const MAX_DOM_NODES_VISITED: usize = 50_000;
const MAX_SCORED_CANDIDATES: usize = 2_000;
const MAX_TEXT_SCAN_NODES: usize = 4_000;

#[derive(Debug, Clone)]
pub struct ExtractedArticle {
    pub title: Option<String>,
    pub byline: Option<String>,
    pub excerpt: String,
    pub content_html: String,
    pub plain_text: String,
    pub coordinates: DocumentCoordinates,
}

#[derive(Debug, Clone)]
pub struct CleanedHtmlFragment {
    pub content_html: String,
    pub plain_text: String,
    pub excerpt: String,
}

const FORBIDDEN_TAGS: &[&str] = &[
    "script", "style", "noscript", "iframe", "object", "embed", "form", "input", "button",
    "select", "textarea", "svg", "canvas", "meta", "link", "base", "template",
];

const NOISE_ROLES_AND_TAGS: &[&str] = &["nav", "footer", "aside", "dialog", "menu"];

/// Cleans an inline feed HTML fragment (strips scripts/handlers/unsafe URLs, resolves relative
/// `href`/`src` links against `base_url`, and produces deterministic `\n\n`-delimited `plain_text`
/// aligned with `coordinates::build_coordinates`).
pub fn clean_html_fragment(raw_html: &str, base_url: Option<&Url>) -> CleanedHtmlFragment {
    if raw_html.trim().is_empty() {
        return CleanedHtmlFragment {
            content_html: String::new(),
            plain_text: String::new(),
            excerpt: String::new(),
        };
    }

    let fragment = Html::parse_fragment(raw_html);
    let mut html_out = String::new();
    let mut text_blocks: Vec<String> = Vec::new();
    let mut inline_acc = String::new();

    render_clean_children(
        fragment.root_element(),
        base_url,
        false,
        &mut html_out,
        &mut text_blocks,
        &mut inline_acc,
    );
    flush_inline_block(&mut inline_acc, &mut text_blocks);

    let plain_text = normalize_plain_text(&text_blocks.join("\n\n"));
    let content_html = if html_out.trim().is_empty() && !plain_text.is_empty() {
        plain_text_to_paragraphs_html(&plain_text)
    } else {
        html_out.trim().to_string()
    };
    let excerpt = make_excerpt(&plain_text, 200);

    CleanedHtmlFragment {
        content_html,
        plain_text,
        excerpt,
    }
}

/// Extracts main readable article content, sanitized HTML, normalized plain text, and deterministic
/// Unicode code-point `DocumentCoordinates` from a full web page HTML document (Readability algorithm).
pub fn extract_article(raw_html: &str, page_url: Option<&Url>) -> LumiResult<ExtractedArticle> {
    if raw_html.trim().is_empty() {
        return Err(LumiError::new(
            ErrorCode::ParseFailed,
            "Cannot extract article from empty HTML document",
        ));
    }

    let doc = Html::parse_document(raw_html);
    let effective_base = resolve_document_base(&doc, page_url);
    let base_ref = effective_base.as_ref().or(page_url);

    let title = extract_document_title(&doc);
    let byline = extract_document_byline(&doc);

    // Score candidate DOM containers by paragraph density, CJK/Latin sentence punctuation,
    // semantic markup bonus, and link-density penalty.
    let best_root = select_best_article_root(&doc);

    let mut html_out = String::new();
    let mut text_blocks: Vec<String> = Vec::new();
    let mut inline_acc = String::new();

    if let Some(root_el) = best_root {
        render_clean_children(
            root_el,
            base_ref,
            true,
            &mut html_out,
            &mut text_blocks,
            &mut inline_acc,
        );
        flush_inline_block(&mut inline_acc, &mut text_blocks);
    }

    // Fallback to `<body>` if scored root produced negligible text
    let mut plain_text = normalize_plain_text(&text_blocks.join("\n\n"));
    if plain_text.chars().count() < 40 {
        if let Ok(body_sel) = Selector::parse("body") {
            if let Some(body_el) = doc.select(&body_sel).next() {
                html_out.clear();
                text_blocks.clear();
                inline_acc.clear();
                render_clean_children(
                    body_el,
                    base_ref,
                    true,
                    &mut html_out,
                    &mut text_blocks,
                    &mut inline_acc,
                );
                flush_inline_block(&mut inline_acc, &mut text_blocks);
                plain_text = normalize_plain_text(&text_blocks.join("\n\n"));
            }
        }
    }

    if plain_text.is_empty() {
        return Err(LumiError::new(
            ErrorCode::ParseFailed,
            "Readability could not locate readable text content in HTML page",
        ));
    }

    let content_html = if html_out.trim().is_empty() {
        plain_text_to_paragraphs_html(&plain_text)
    } else {
        html_out.trim().to_string()
    };
    let excerpt = make_excerpt(&plain_text, 200);
    let coordinates = build_coordinates(0, &plain_text);

    Ok(ExtractedArticle {
        title,
        byline,
        excerpt,
        content_html,
        plain_text,
        coordinates,
    })
}

fn select_best_article_root<'a>(doc: &'a Html) -> Option<ElementRef<'a>> {
    let mut scores: HashMap<_, (f64, ElementRef<'a>)> = HashMap::new();

    if let Ok(sel) = Selector::parse("p, pre, blockquote, li") {
        for el in doc.select(&sel).take(MAX_SCORED_CANDIDATES) {
            if has_noise_ancestor(el) {
                continue;
            }
            let text = collect_visible_text(el);
            let trimmed = text.trim();
            let char_len = effective_text_weight(trimmed);
            if char_len < 20.0 {
                continue;
            }

            let punct_count = trimmed
                .chars()
                .filter(|c| {
                    matches!(
                        c,
                        ',' | '，' | '。' | '.' | ';' | '；' | '!' | '！' | '?' | '？'
                    )
                })
                .count() as f64;
            let base_points = 1.0 + punct_count.min(12.0) + (char_len / 80.0).min(6.0);

            if let Some(parent) = el.parent().and_then(ElementRef::wrap) {
                let entry = scores
                    .entry(parent.id())
                    .or_insert_with(|| (intrinsic_element_bonus(parent), parent));
                entry.0 += base_points;

                if let Some(grand) = parent.parent().and_then(ElementRef::wrap) {
                    let g_entry = scores
                        .entry(grand.id())
                        .or_insert_with(|| (intrinsic_element_bonus(grand), grand));
                    g_entry.0 += base_points * 0.5;
                }
            }
        }
    }

    // Also seed explicit semantic roots (`article`, `main`, `[itemprop="articleBody"]`)
    if let Ok(sem_sel) =
        Selector::parse("article, main, [role=\"main\"], [itemprop=\"articleBody\"]")
    {
        for el in doc.select(&sem_sel) {
            if is_boilerplate_element(el) {
                continue;
            }
            let weight = effective_text_weight(collect_visible_text(el).trim());
            if weight >= 40.0 {
                let entry = scores
                    .entry(el.id())
                    .or_insert_with(|| (intrinsic_element_bonus(el), el));
                entry.0 += (weight / 120.0).min(25.0);
            }
        }
    }

    let mut best: Option<(f64, ElementRef<'a>)> = None;
    for (_, (raw_score, el)) in scores {
        let ld = compute_link_density(el);
        let adjusted = raw_score * (1.0 - ld).max(0.05);
        if best.as_ref().is_none_or(|(b_score, _)| adjusted > *b_score) {
            best = Some((adjusted, el));
        }
    }

    best.map(|(_, el)| el)
}

fn intrinsic_element_bonus(el: ElementRef<'_>) -> f64 {
    let tag = el.value().name();
    let mut score = match tag {
        "article" => 30.0,
        "main" => 25.0,
        "section" | "div" => 5.0,
        "aside" | "nav" | "footer" | "header" => -30.0,
        _ => 0.0,
    };

    if el.value().attr("itemprop") == Some("articleBody") || el.value().attr("role") == Some("main")
    {
        score += 30.0;
    }

    let hint = element_class_id_hint(el);
    if contains_any(
        &hint,
        &[
            "article", "content", "entry", "post", "story", "markdown", "prose", "body", "main",
        ],
    ) {
        score += 20.0;
    }
    if contains_any(
        &hint,
        &[
            "comment", "sidebar", "footer", "nav", "menu", "share", "social", "related", "promo",
            "advert", "sponsor", "cookie", "banner", "widget", "popup",
        ],
    ) {
        score -= 35.0;
    }
    score
}

fn has_noise_ancestor(el: ElementRef<'_>) -> bool {
    let mut cur = Some(el);
    while let Some(node) = cur {
        let tag = node.value().name();
        if FORBIDDEN_TAGS.contains(&tag)
            || NOISE_ROLES_AND_TAGS.contains(&tag)
            || is_boilerplate_element(node)
        {
            return true;
        }
        cur = node.parent().and_then(ElementRef::wrap);
    }
    false
}

fn is_boilerplate_element(el: ElementRef<'_>) -> bool {
    let tag = el.value().name();
    if NOISE_ROLES_AND_TAGS.contains(&tag) {
        return true;
    }
    if matches!(
        el.value().attr("role"),
        Some("navigation" | "banner" | "contentinfo" | "complementary")
    ) {
        return true;
    }
    if el.value().attr("aria-hidden") == Some("true") || el.value().attr("hidden").is_some() {
        return true;
    }
    let hint = element_class_id_hint(el);
    if contains_any(&hint, &["article", "entry", "post-content", "main-content"]) {
        return false;
    }
    contains_any(
        &hint,
        &[
            "comment-list",
            "comments",
            "sidebar",
            "site-footer",
            "site-header",
            "navbar",
            "breadcrumb",
            "share-buttons",
            "cookie-banner",
            "newsletter-signup",
            "related-posts",
        ],
    )
}

fn compute_link_density(el: ElementRef<'_>) -> f64 {
    let total = collect_visible_text(el).chars().count();
    if total == 0 {
        return 0.0;
    }
    let Ok(a_sel) = Selector::parse("a") else {
        return 0.0;
    };
    let link_chars: usize = el
        .select(&a_sel)
        .take(512)
        .map(|a| collect_visible_text(a).chars().count())
        .sum();
    (link_chars as f64 / total as f64).clamp(0.0, 1.0)
}

fn effective_text_weight(s: &str) -> f64 {
    s.chars()
        .map(|c| {
            if ('\u{4E00}'..='\u{9FFF}').contains(&c) {
                2.2
            } else if c.is_whitespace() {
                0.2
            } else {
                1.0
            }
        })
        .sum()
}

fn collect_visible_text(el: ElementRef<'_>) -> String {
    let mut out = String::new();
    for node in el.descendants().take(MAX_TEXT_SCAN_NODES) {
        if let Node::Text(t) = node.value() {
            let mut blocked = false;
            let mut anc = node.parent();
            let mut hops = 0usize;
            while let Some(p) = anc {
                hops += 1;
                if hops > MAX_DOM_RENDER_DEPTH {
                    break;
                }
                if let Node::Element(pe) = p.value() {
                    if FORBIDDEN_TAGS.contains(&pe.name()) {
                        blocked = true;
                        break;
                    }
                }
                anc = p.parent();
            }
            if !blocked {
                out.push_str(t);
            }
        }
    }
    out
}

enum RenderOp<'a> {
    Text(&'a str),
    EnterElement {
        el: ElementRef<'a>,
        depth: usize,
    },
    ExitElement {
        close_tag: Option<&'static str>,
        is_block: bool,
    },
}

/// Iterative, explicit-heap-stack DOM renderer with hard depth (`MAX_DOM_RENDER_DEPTH`) and
/// node-count (`MAX_DOM_NODES_VISITED`) bounds so deeply nested adversarial HTML (`<div>` x 100,000)
/// can never overflow a 2 MiB thread stack.
fn render_clean_children<'a>(
    root: ElementRef<'a>,
    base_url: Option<&Url>,
    strip_boilerplate: bool,
    html_out: &mut String,
    text_blocks: &mut Vec<String>,
    inline_acc: &mut String,
) {
    let mut stack: Vec<RenderOp<'a>> = Vec::new();
    push_children_reversed(&mut stack, root, 0);

    let mut visited = 0usize;
    while let Some(op) = stack.pop() {
        visited += 1;
        if visited > MAX_DOM_NODES_VISITED {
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
            } => {
                if let Some(out_tag) = close_tag {
                    html_out.push_str("</");
                    html_out.push_str(out_tag);
                    html_out.push('>');
                }
                if is_block {
                    flush_inline_block(inline_acc, text_blocks);
                }
            }
            RenderOp::EnterElement { el, depth } => {
                let val = el.value();
                let tag = val.name();
                if FORBIDDEN_TAGS.contains(&tag) {
                    continue;
                }
                if strip_boilerplate && is_boilerplate_element(el) {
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
                    if let Some(src) = val
                        .attr("src")
                        .or_else(|| val.attr("data-src"))
                        .and_then(|raw| sanitize_media_url(raw, base_url))
                    {
                        html_out.push_str("<img src=\"");
                        html_out.push_str(&escape_html_attr(&src));
                        html_out.push('"');
                        if let Some(alt) = val.attr("alt").map(str::trim).filter(|a| !a.is_empty())
                        {
                            html_out.push_str(" alt=\"");
                            html_out.push_str(&escape_html_attr(alt));
                            html_out.push('"');
                        }
                        html_out.push_str(" loading=\"lazy\">");
                    }
                    continue;
                }

                let is_block = is_block_tag(tag);
                if is_block {
                    flush_inline_block(inline_acc, text_blocks);
                }

                // Beyond `MAX_DOM_RENDER_DEPTH`, flatten excess wrapper tags while still extracting
                // bounded text nodes up to `MAX_DOM_NODES_VISITED` without emitting deeper markup.
                let emitted_tag = if depth < MAX_DOM_RENDER_DEPTH {
                    map_allowed_tag(tag)
                } else {
                    None
                };

                if let Some(out_tag) = emitted_tag {
                    html_out.push('<');
                    html_out.push_str(out_tag);
                    if out_tag == "a" {
                        if let Some(href) = val
                            .attr("href")
                            .and_then(|raw| sanitize_link_url(raw, base_url))
                        {
                            html_out.push_str(" href=\"");
                            html_out.push_str(&escape_html_attr(&href));
                            html_out.push_str("\" rel=\"noopener noreferrer\"");
                        }
                    }
                    html_out.push('>');
                }

                stack.push(RenderOp::ExitElement {
                    close_tag: emitted_tag,
                    is_block,
                });
                push_children_reversed(&mut stack, el, depth.saturating_add(1));
            }
        }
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

fn is_block_tag(tag: &str) -> bool {
    matches!(
        tag,
        "p" | "div"
            | "section"
            | "article"
            | "main"
            | "header"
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

fn map_allowed_tag(tag: &str) -> Option<&'static str> {
    match tag {
        "p" => Some("p"),
        "h1" => Some("h2"),
        "h2" => Some("h2"),
        "h3" => Some("h3"),
        "h4" => Some("h4"),
        "h5" => Some("h5"),
        "h6" => Some("h6"),
        "blockquote" => Some("blockquote"),
        "pre" => Some("pre"),
        "code" => Some("code"),
        "ul" => Some("ul"),
        "ol" => Some("ol"),
        "li" => Some("li"),
        "figure" => Some("figure"),
        "figcaption" => Some("figcaption"),
        "table" => Some("table"),
        "thead" => Some("thead"),
        "tbody" => Some("tbody"),
        "tr" => Some("tr"),
        "th" => Some("th"),
        "td" => Some("td"),
        "a" => Some("a"),
        "strong" | "b" => Some("strong"),
        "em" | "i" => Some("em"),
        "u" => Some("u"),
        "del" | "s" => Some("del"),
        "sup" => Some("sup"),
        "sub" => Some("sub"),
        "div" | "section" | "article" | "main" => Some("div"),
        _ => None,
    }
}

pub fn sanitize_link_url(raw: &str, base_url: Option<&Url>) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with('#') {
        return Some(trimmed.to_string());
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("mailto:") {
        return Some(trimmed.to_string());
    }
    if lower.starts_with("javascript:")
        || lower.starts_with("vbscript:")
        || lower.starts_with("data:")
    {
        return None;
    }
    if let Ok(parsed) = Url::parse(trimmed) {
        if matches!(parsed.scheme(), "http" | "https") {
            return Some(parsed.to_string());
        }
        return None;
    }
    let base = base_url?;
    let joined = base.join(trimmed).ok()?;
    if matches!(joined.scheme(), "http" | "https") {
        Some(joined.to_string())
    } else {
        None
    }
}

pub fn sanitize_media_url(raw: &str, base_url: Option<&Url>) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("data:image/") && trimmed.len() <= 64 * 1024 {
        return Some(trimmed.to_string());
    }
    if let Ok(parsed) = Url::parse(trimmed) {
        if matches!(parsed.scheme(), "http" | "https") {
            return Some(parsed.to_string());
        }
        return None;
    }
    let base = base_url?;
    let joined = base.join(trimmed).ok()?;
    if matches!(joined.scheme(), "http" | "https") {
        Some(joined.to_string())
    } else {
        None
    }
}

fn resolve_document_base(doc: &Html, fallback: Option<&Url>) -> Option<Url> {
    let sel = Selector::parse("base[href]").ok()?;
    let href = doc.select(&sel).next()?.value().attr("href")?.trim();
    if let Ok(abs) = Url::parse(href) {
        if matches!(abs.scheme(), "http" | "https") {
            return Some(abs);
        }
    }
    fallback.and_then(|b| b.join(href).ok())
}

fn extract_document_title(doc: &Html) -> Option<String> {
    if let Ok(og_sel) = Selector::parse("meta[property=\"og:title\"], meta[name=\"twitter:title\"]")
    {
        for m in doc.select(&og_sel) {
            if let Some(c) = m.value().attr("content") {
                let norm = normalize_plain_text(c);
                if !norm.is_empty() {
                    return Some(norm);
                }
            }
        }
    }
    if let Ok(h1_sel) = Selector::parse("article h1, main h1, h1") {
        if let Some(h1) = doc.select(&h1_sel).next() {
            let norm = normalize_plain_text(&collect_visible_text(h1));
            if !norm.is_empty() {
                return Some(norm);
            }
        }
    }
    if let Ok(t_sel) = Selector::parse("title") {
        if let Some(t) = doc.select(&t_sel).next() {
            let norm = normalize_plain_text(&collect_visible_text(t));
            if !norm.is_empty() {
                return Some(norm);
            }
        }
    }
    None
}

fn extract_document_byline(doc: &Html) -> Option<String> {
    if let Ok(m_sel) = Selector::parse("meta[name=\"author\"], meta[property=\"article:author\"]") {
        for m in doc.select(&m_sel) {
            if let Some(c) = m.value().attr("content") {
                let norm = normalize_plain_text(c);
                if !norm.is_empty() {
                    return Some(norm);
                }
            }
        }
    }
    if let Ok(rel_sel) = Selector::parse("[rel=\"author\"], [itemprop=\"author\"]") {
        if let Some(el) = doc.select(&rel_sel).next() {
            let norm = normalize_plain_text(&collect_visible_text(el));
            if !norm.is_empty() && norm.chars().count() <= 80 {
                return Some(norm);
            }
        }
    }
    None
}

fn element_class_id_hint(el: ElementRef<'_>) -> String {
    let cls = el.value().attr("class").unwrap_or("");
    let id = el.value().attr("id").unwrap_or("");
    format!("{cls} {id}").to_ascii_lowercase()
}

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| haystack.contains(n))
}

fn plain_text_to_paragraphs_html(plain_text: &str) -> String {
    plain_text
        .split("\n\n")
        .filter(|b| !b.trim().is_empty())
        .map(|b| format!("<p>{}</p>", escape_html_text(b.trim())))
        .collect::<Vec<_>>()
        .join("")
}

pub fn make_excerpt(plain_text: &str, max_chars: usize) -> String {
    let single_line = plain_text.replace('\n', " ");
    let trimmed = single_line.trim();
    let count = trimmed.chars().count();
    if count <= max_chars {
        return trimmed.to_string();
    }
    let prefix: String = trimmed.chars().take(max_chars).collect();
    format!("{}…", prefix.trim_end())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_main_article_strips_sidebar_and_resolves_relative_urls() {
        let html = r#"<!doctype html>
        <html>
          <head>
            <title>Rust 双栖阅读架构深度解析 - TechSite</title>
            <meta name="author" content="Zephyr">
          </head>
          <body>
            <nav class="navbar"><a href="/home">首页</a><a href="/about">关于</a></nav>
            <aside class="sidebar"><a href="/ad1">广告链接一</a><a href="/ad2">广告链接二</a></aside>
            <article class="post-content">
              <h1>Rust 双栖阅读架构深度解析</h1>
              <p>第一段介绍事件溯源与 SQLite WAL 的核心优势。通过确定性重放保证数据零丢失！</p>
              <p>第二段验证相对链接 <a href="/docs/guide">阅读指南</a> 与危险链接 <a href="javascript:evil()">点我</a> 以及图片 <img src="images/diagram.png" alt="架构图" onerror="alert(1)">。</p>
              <script>window.stealCookies();</script>
            </article>
            <footer class="site-footer">Copyright 2026</footer>
          </body>
        </html>"#;

        let base = Url::parse("https://blog.example.com/posts/2026/").unwrap();
        let extracted = extract_article(html, Some(&base)).unwrap();

        assert_eq!(
            extracted.title.as_deref(),
            Some("Rust 双栖阅读架构深度解析")
        );
        assert_eq!(extracted.byline.as_deref(), Some("Zephyr"));
        assert!(!extracted.content_html.contains("<script"));
        assert!(!extracted.content_html.contains("onerror"));
        assert!(!extracted.content_html.contains("javascript:"));
        assert!(!extracted.content_html.contains("广告链接一"));
        assert!(extracted
            .content_html
            .contains("href=\"https://blog.example.com/docs/guide\""));
        assert!(extracted
            .content_html
            .contains("src=\"https://blog.example.com/posts/2026/images/diagram.png\""));
        assert!(extracted.coordinates.block_offsets.len() >= 3);
        assert!(extracted.coordinates.sentence_offsets.len() >= 4);
    }

    #[test]
    fn survives_deeply_nested_adversarial_dom_without_stack_overflow() {
        // Note: html5ever's tree builder drops tags past its internal ~512 stack limit or builds
        // deep chains depending on elements; test 15,000 nested divs on a constrained 2 MiB thread!
        let depth = 15_000;
        let mut payload = String::with_capacity(depth * 11 + 128);
        payload.push_str("<html><body><article>");
        for _ in 0..depth {
            payload.push_str("<div>");
        }
        payload
            .push_str("<p>Deep core readable sentence that must not crash the worker thread.</p>");
        for _ in 0..depth {
            payload.push_str("</div>");
        }
        payload.push_str("</article></body></html>");

        let handle = std::thread::Builder::new()
            .stack_size(2 * 1024 * 1024)
            .spawn(move || {
                let frag = clean_html_fragment(&payload, None);
                let _ = extract_article(&payload, None);
                frag.content_html.len()
            })
            .unwrap();
        let out_len = handle
            .join()
            .expect("2 MiB worker thread must not overflow stack");
        assert!(out_len > 0);
    }
}
