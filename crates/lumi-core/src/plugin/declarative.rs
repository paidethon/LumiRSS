//! Closed, deterministic declarative plugin template evaluator.
//!
//! Zero `eval`, zero regex, zero loops, bounded input (`<= 4096` bytes) and
//! bounded output (`<= 64 KiB`), producing sanitized plain text only.

use crate::agent::{FencedContextBundle, FencedHighlightItem, FencedVocabItem};
use crate::error::{ErrorCode, LumiError, LumiResult};
use crate::plugin::manifest::PLUGIN_TEMPLATE_MAX_BYTES;

const PLUGIN_RENDER_MAX_BYTES: usize = 64 * 1024;
const MAX_JOIN_SEPARATOR_BYTES: usize = 32;

/// Capabilities referenced by placeholders inside a declarative template.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TemplateRequirements {
    pub uses_context: bool,
    pub uses_highlights: bool,
    pub uses_vocab: bool,
}

/// Fenced data supplied to `render_template`. Every slice originates from
/// `CapabilityBroker` over `FencedStoreView`.
#[derive(Debug, Clone, Copy, Default)]
pub struct TemplateContext<'a> {
    pub bundle: Option<&'a FencedContextBundle>,
    pub highlights: Option<&'a [FencedHighlightItem]>,
    pub vocab: Option<&'a [FencedVocabItem]>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TemplateExpr {
    ManifestVisibleChars,
    ManifestVisibleChapters,
    ManifestCursorChapter,
    ManifestCursorFingerprint,
    SpansCount,
    SpansFencedJoin(String),
    HighlightsCount,
    VocabCount,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TemplatePart<'a> {
    Literal(&'a str),
    Expr(TemplateExpr),
}

/// Inspects a declarative template and validates that every `{{ ... }}` token
/// belongs to the closed expression allowlist.
pub fn inspect_template_requirements(template: &str) -> LumiResult<TemplateRequirements> {
    let parts = parse_template(template)?;
    let mut req = TemplateRequirements::default();
    for part in parts {
        if let TemplatePart::Expr(expr) = part {
            match expr {
                TemplateExpr::ManifestVisibleChars
                | TemplateExpr::ManifestVisibleChapters
                | TemplateExpr::ManifestCursorChapter
                | TemplateExpr::ManifestCursorFingerprint
                | TemplateExpr::SpansCount
                | TemplateExpr::SpansFencedJoin(_) => req.uses_context = true,
                TemplateExpr::HighlightsCount => req.uses_highlights = true,
                TemplateExpr::VocabCount => req.uses_vocab = true,
            }
        }
    }
    Ok(req)
}

/// Evaluates a closed declarative template against fenced context data and
/// returns sanitized plain text.
pub fn render_template(template: &str, ctx: &TemplateContext<'_>) -> LumiResult<String> {
    let parts = parse_template(template)?;
    let mut out = String::new();
    for part in parts {
        match part {
            TemplatePart::Literal(lit) => {
                push_bounded(&mut out, &sanitize_plain_text(lit))?;
            }
            TemplatePart::Expr(expr) => {
                let value = eval_expr(&expr, ctx)?;
                push_bounded(&mut out, &value)?;
            }
        }
    }
    Ok(out)
}

/// Sanitizes untrusted or rendered text to safe plain text by normalizing line
/// endings, stripping control / zero-width / bidi scalars, and escaping angle
/// brackets so raw HTML tags cannot appear.
pub fn sanitize_plain_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push('\n');
            }
            '\n' | '\t' => out.push(ch),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            c if c.is_control() || is_invisible_bidi_or_zw(c) => {}
            c => out.push(c),
        }
    }
    out
}

fn is_invisible_bidi_or_zw(c: char) -> bool {
    matches!(
        c,
        '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2069}'
            | '\u{FEFF}'
    )
}

fn push_bounded(out: &mut String, piece: &str) -> LumiResult<()> {
    if out.len().saturating_add(piece.len()) > PLUGIN_RENDER_MAX_BYTES {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            format!(
                "Rendered plugin output exceeds maximum size of {PLUGIN_RENDER_MAX_BYTES} bytes"
            ),
        ));
    }
    out.push_str(piece);
    Ok(())
}

fn parse_template(template: &str) -> LumiResult<Vec<TemplatePart<'_>>> {
    if template.len() > PLUGIN_TEMPLATE_MAX_BYTES {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            format!(
                "Plugin template_body exceeds maximum size of {PLUGIN_TEMPLATE_MAX_BYTES} bytes"
            ),
        ));
    }
    let mut parts = Vec::new();
    let mut rest = template;
    while let Some(open_idx) = rest.find("{{") {
        let literal = &rest[..open_idx];
        if literal.contains("}}") {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                "Unexpected closing template delimiter '}}'",
            ));
        }
        if !literal.is_empty() {
            parts.push(TemplatePart::Literal(literal));
        }
        let after_open = &rest[open_idx + 2..];
        let close_idx = after_open.find("}}").ok_or_else(|| {
            LumiError::new(
                ErrorCode::ValidationFailed,
                "Unclosed plugin template expression '{{'",
            )
        })?;
        let inner = &after_open[..close_idx];
        if inner.contains("{{") {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                "Nested plugin template expressions are forbidden",
            ));
        }
        parts.push(TemplatePart::Expr(parse_expr(inner)?));
        rest = &after_open[close_idx + 2..];
    }
    if rest.contains("}}") {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Unexpected closing template delimiter '}}'",
        ));
    }
    if !rest.is_empty() {
        parts.push(TemplatePart::Literal(rest));
    }
    Ok(parts)
}

fn parse_expr(raw: &str) -> LumiResult<TemplateExpr> {
    let trimmed = raw.trim();
    match trimmed {
        "manifest.visible_chars" => return Ok(TemplateExpr::ManifestVisibleChars),
        "manifest.visible_chapters" => return Ok(TemplateExpr::ManifestVisibleChapters),
        "manifest.cursor_chapter" => return Ok(TemplateExpr::ManifestCursorChapter),
        "manifest.cursor_fingerprint" => return Ok(TemplateExpr::ManifestCursorFingerprint),
        _ => {}
    }

    if let Some((lhs_raw, rhs_raw)) = trimmed.split_once('|') {
        let lhs = lhs_raw.trim();
        let rhs = rhs_raw.trim();
        match (lhs, rhs) {
            ("spans", "count") => return Ok(TemplateExpr::SpansCount),
            ("highlights", "count") => return Ok(TemplateExpr::HighlightsCount),
            ("vocab", "count") => return Ok(TemplateExpr::VocabCount),
            ("spans", filter) if filter.starts_with("fenced_join") => {
                let sep = parse_fenced_join_arg(filter)?;
                return Ok(TemplateExpr::SpansFencedJoin(sep));
            }
            _ => {}
        }
    }

    Err(LumiError::new(
        ErrorCode::ValidationFailed,
        format!("Unsupported plugin template expression '{trimmed}'"),
    ))
}

fn parse_fenced_join_arg(filter: &str) -> LumiResult<String> {
    let after_name = filter
        .strip_prefix("fenced_join")
        .map(str::trim_start)
        .ok_or_else(|| {
            LumiError::new(
                ErrorCode::ValidationFailed,
                "Invalid fenced_join expression",
            )
        })?;
    let inside = after_name
        .strip_prefix('(')
        .and_then(|s| s.strip_suffix(')'))
        .map(str::trim)
        .ok_or_else(|| {
            LumiError::new(
                ErrorCode::ValidationFailed,
                "fenced_join requires a single quoted separator argument",
            )
        })?;
    let (quote, body) =
        if let Some(inner) = inside.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
            ('"', inner)
        } else if let Some(inner) = inside.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
            ('\'', inner)
        } else {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                "fenced_join separator must be a quoted string literal",
            ));
        };

    let mut sep = String::with_capacity(body.len());
    let mut chars = body.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            let escaped = chars.next().ok_or_else(|| {
                LumiError::new(
                    ErrorCode::ValidationFailed,
                    "Trailing escape in fenced_join separator",
                )
            })?;
            match escaped {
                'n' | 'r' => sep.push('\n'),
                't' => sep.push('\t'),
                '\\' => sep.push('\\'),
                '"' => sep.push('"'),
                '\'' => sep.push('\''),
                _ => {
                    return Err(LumiError::new(
                        ErrorCode::ValidationFailed,
                        "Unsupported escape sequence in fenced_join separator",
                    ));
                }
            }
        } else if ch == quote {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                "Unexpected unescaped quote in fenced_join separator",
            ));
        } else {
            sep.push(ch);
        }
        if sep.len() > MAX_JOIN_SEPARATOR_BYTES {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                format!("fenced_join separator exceeds {MAX_JOIN_SEPARATOR_BYTES} bytes"),
            ));
        }
    }
    Ok(sanitize_plain_text(&sep))
}

fn eval_expr(expr: &TemplateExpr, ctx: &TemplateContext<'_>) -> LumiResult<String> {
    match expr {
        TemplateExpr::ManifestVisibleChars => {
            let bundle = require_bundle(ctx)?;
            Ok(bundle.manifest().visible_chars.to_string())
        }
        TemplateExpr::ManifestVisibleChapters => {
            let bundle = require_bundle(ctx)?;
            Ok(bundle.manifest().visible_chapters.to_string())
        }
        TemplateExpr::ManifestCursorChapter => {
            let bundle = require_bundle(ctx)?;
            Ok(bundle.manifest().cursor_chapter.to_string())
        }
        TemplateExpr::ManifestCursorFingerprint => {
            let bundle = require_bundle(ctx)?;
            Ok(sanitize_plain_text(&bundle.manifest().cursor_fingerprint))
        }
        TemplateExpr::SpansCount => {
            let bundle = require_bundle(ctx)?;
            Ok(bundle.spans().len().to_string())
        }
        TemplateExpr::SpansFencedJoin(sep) => {
            let bundle = require_bundle(ctx)?;
            let mut joined = String::new();
            for (idx, span) in bundle.spans().iter().enumerate() {
                if idx > 0 {
                    push_bounded(&mut joined, sep)?;
                }
                push_bounded(&mut joined, &sanitize_plain_text(&span.text))?;
            }
            Ok(joined)
        }
        TemplateExpr::HighlightsCount => {
            let items = ctx.highlights.ok_or_else(|| {
                LumiError::new(
                    ErrorCode::Forbidden,
                    "read_annotations capability is required to evaluate highlights",
                )
            })?;
            Ok(items.len().to_string())
        }
        TemplateExpr::VocabCount => {
            let items = ctx.vocab.ok_or_else(|| {
                LumiError::new(
                    ErrorCode::Forbidden,
                    "read_vocab_cards capability is required to evaluate vocab",
                )
            })?;
            Ok(items.len().to_string())
        }
    }
}

fn require_bundle<'a>(ctx: &TemplateContext<'a>) -> LumiResult<&'a FencedContextBundle> {
    ctx.bundle.ok_or_else(|| {
        LumiError::new(
            ErrorCode::Forbidden,
            "read_fenced_context capability is required to evaluate reading context",
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inspects_closed_template_allowlist_and_rejects_arbitrary_expressions() {
        let req = inspect_template_requirements(
            "Chars={{ manifest.visible_chars }}, Ch={{ manifest.visible_chapters }}, Cur={{ manifest.cursor_chapter }}, FP={{ manifest.cursor_fingerprint }}, N={{ spans | count }}\n{{ spans | fenced_join(\"\\n\") }}\nH={{ highlights | count }} V={{ vocab | count }}",
        )
        .unwrap();
        assert!(req.uses_context);
        assert!(req.uses_highlights);
        assert!(req.uses_vocab);

        for invalid in [
            "{{ eval(1+1) }}",
            "{{ for s in spans }}",
            "{{ secret.token }}",
            "{{ manifest.total_chars }}",
            "{{ spans | fenced_join(\"\")",
            "stray }}",
            "{{ {{ spans | count }} }}",
            "{{ spans | fenced_join(unquoted) }}",
        ] {
            assert_eq!(
                inspect_template_requirements(invalid).unwrap_err().code(),
                ErrorCode::ValidationFailed,
                "expected ValidationFailed for {invalid}"
            );
        }
    }

    #[test]
    fn renders_static_and_sanitizes_html_and_bidi_controls() {
        let out = render_template(
            "Hello <script>alert(1)</script>\u{202E}\u{200B}\x07\r\nWorld!",
            &TemplateContext::default(),
        )
        .unwrap();
        assert_eq!(out, "Hello &lt;script&gt;alert(1)&lt;/script&gt;\nWorld!");

        let items = vec![FencedHighlightItem {
            id: "h1".into(),
            document_id: "d1".into(),
            revision_id: "r1".into(),
            chapter_index: 0,
            block_index: 0,
            sentence_index: 0,
            char_start: 0,
            char_end: 5,
            excerpt: "hello".into(),
            user_comment: String::new(),
            color: "yellow".into(),
            updated_at: 0,
        }];
        let rendered = render_template(
            "Highlights: {{ highlights | count }}",
            &TemplateContext {
                bundle: None,
                highlights: Some(&items),
                vocab: None,
            },
        )
        .unwrap();
        assert_eq!(rendered, "Highlights: 1");
    }
}
