//! Exhaustive boundary matrix for `lumi_core::rules` and `lumi_core::capture`.
//!
//! Live filter enums, not the older names:
//! - Content is `FilterField::PlainText`. There is no `SourceTitle` field.
//!   Source identity is `FilterScope::Sources` (exact id). Host identity is
//!   `FilterOperator::DomainIs` (dot-boundary host suffix).
//! - Operators are `Contains`, `NotContains`, `Equals`, `DomainIs`,
//!   `MatchesRegex`, and `NotMatchesRegex`. Prefix and suffix are anchored
//!   regex (`^` / `$`).
//! - `FilterField::AnyText` ORs title, summary, plain text, author, and URL.

use lumi_core::capture::{
    execute_capture_rule, list_site_catalog, match_site_catalog, validate_capture_rule,
    CaptureExecutionOutput, MAX_CAPTURE_TOTAL_BYTES,
};
use lumi_core::db::user::CandidateFeedDocument;
use lumi_core::error::ErrorCode;
use lumi_core::feed::{deterministic_document_id, parse_flexible_timestamp_ms};
use lumi_core::models::{
    DomainCommand, FilterCondition, FilterField, FilterMatchMode, FilterOperator, FilterRule,
    FilterRuleActions, FilterScope, MediaKind, RuleValidationState, SiteCaptureRule, ViewMode,
};
use lumi_core::rules::{
    build_safe_regex, plan_ingest_rule_commands, plan_manual_rule_commands,
    validate_filter_rule_input, CompiledFilterRuleSet, RuleEvalContext, MAX_EVAL_TEXT_BYTES,
    MAX_RULES_PER_USER,
};
use url::Url;

const CRAB: &str = "\u{1F980}";
const EXT_B: &str = "\u{2070E}";
const FAMILY: &str = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}\u{200D}\u{1F466}";
const MAN_WOMAN: &str = "\u{1F468}\u{200D}\u{1F469}";
const EMOJI_FULL: &str =
    "\u{1F980}\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}\u{200D}\u{1F466}\u{2070E}";
const UNICORN: &str = "\u{1F984}";

const TITLE_CHARS: usize = 512;
const AUTHOR_CHARS: usize = 256;
const SUMMARY_BYTES: usize = 4096;
const CONTENT_BYTES: usize = 128 * 1024;

const FIELDS: [FilterField; 6] = [
    FilterField::Title,
    FilterField::Summary,
    FilterField::PlainText,
    FilterField::Author,
    FilterField::Url,
    FilterField::AnyText,
];

const OPERATORS: [FilterOperator; 6] = [
    FilterOperator::Contains,
    FilterOperator::NotContains,
    FilterOperator::Equals,
    FilterOperator::DomainIs,
    FilterOperator::MatchesRegex,
    FilterOperator::NotMatchesRegex,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Slot {
    Title,
    Summary,
    Plain,
    Author,
    Url,
}

const SLOTS: [Slot; 5] = [
    Slot::Title,
    Slot::Summary,
    Slot::Plain,
    Slot::Author,
    Slot::Url,
];

#[derive(Clone, Copy)]
enum Edge {
    Start,
    End,
}

struct ScriptCase {
    name: &'static str,
    full: &'static str,
    full_folded: &'static str,
    prefix: &'static str,
    prefix_folded: &'static str,
    inner: &'static str,
    inner_folded: &'static str,
    suffix: &'static str,
    suffix_folded: &'static str,
    absent: &'static str,
    extras: &'static [&'static str],
}

struct DomainCase {
    raw: &'static str,
    needle: &'static str,
    matches: bool,
}

struct HostCase {
    url: &'static str,
    ids: &'static [&'static str],
}

struct Doc {
    document_id: String,
    source_id: Option<String>,
    folder: Option<String>,
    url: Option<String>,
    title: String,
    summary: String,
    plain: String,
    author: Option<String>,
}

impl Doc {
    fn ctx(&self) -> RuleEvalContext<'_> {
        RuleEvalContext {
            document_id: &self.document_id,
            source_id: self.source_id.as_deref(),
            folder: self.folder.as_deref(),
            canonical_url: self.url.as_deref(),
            title: &self.title,
            summary: &self.summary,
            plain_text: &self.plain,
            author: self.author.as_deref(),
        }
    }
}

fn doc_slot(slot: Slot, text: &str) -> Doc {
    let mut doc = Doc {
        document_id: "doc-matrix".into(),
        source_id: Some("src-matrix".into()),
        folder: Some("News".into()),
        url: None,
        title: String::new(),
        summary: String::new(),
        plain: String::new(),
        author: None,
    };
    match slot {
        Slot::Title => doc.title = text.to_string(),
        Slot::Summary => doc.summary = text.to_string(),
        Slot::Plain => doc.plain = text.to_string(),
        Slot::Author => doc.author = Some(text.to_string()),
        Slot::Url => doc.url = Some(text.to_string()),
    }
    doc
}

fn channel_text(doc: &Doc, slot: Slot) -> &str {
    match slot {
        Slot::Title => doc.title.as_str(),
        Slot::Summary => doc.summary.as_str(),
        Slot::Plain => doc.plain.as_str(),
        Slot::Author => doc.author.as_deref().unwrap_or(""),
        Slot::Url => doc.url.as_deref().unwrap_or(""),
    }
}

fn assert_only_slot(doc: &Doc, slot: Slot, text: &str) {
    if text.is_empty() {
        return;
    }
    for candidate in SLOTS {
        let value = channel_text(doc, candidate);
        if candidate == slot {
            assert_eq!(value, text, "slot {slot:?} should hold the haystack");
        } else {
            assert!(
                value.is_empty(),
                "slot {candidate:?} leaked while testing {slot:?}"
            );
        }
    }
}

fn slots_for(field: FilterField) -> Vec<Slot> {
    match field {
        FilterField::Title => vec![Slot::Title],
        FilterField::Summary => vec![Slot::Summary],
        FilterField::PlainText => vec![Slot::Plain],
        FilterField::Author => vec![Slot::Author],
        FilterField::Url => vec![Slot::Url],
        FilterField::AnyText => SLOTS.to_vec(),
    }
}

fn slot_of(field: FilterField) -> Option<Slot> {
    match field {
        FilterField::Title => Some(Slot::Title),
        FilterField::Summary => Some(Slot::Summary),
        FilterField::PlainText => Some(Slot::Plain),
        FilterField::Author => Some(Slot::Author),
        FilterField::Url => Some(Slot::Url),
        FilterField::AnyText => None,
    }
}

fn fields_for_slot(slot: Slot) -> [FilterField; 2] {
    let specific = match slot {
        Slot::Title => FilterField::Title,
        Slot::Summary => FilterField::Summary,
        Slot::Plain => FilterField::PlainText,
        Slot::Author => FilterField::Author,
        Slot::Url => FilterField::Url,
    };
    [specific, FilterField::AnyText]
}

fn cond(
    field: FilterField,
    operator: FilterOperator,
    value: &str,
    case_sensitive: bool,
) -> FilterCondition {
    FilterCondition {
        field,
        operator,
        value: value.to_string(),
        case_sensitive,
    }
}

fn read_action(mark_read: bool) -> FilterRuleActions {
    FilterRuleActions {
        mark_read: Some(mark_read),
        ..FilterRuleActions::default()
    }
}

fn rule(
    id: &str,
    priority: i32,
    scope: FilterScope,
    mode: FilterMatchMode,
    conditions: Vec<FilterCondition>,
    actions: FilterRuleActions,
) -> FilterRule {
    FilterRule {
        id: id.to_string(),
        name: format!("rule-{id}"),
        enabled: true,
        priority,
        scope,
        match_mode: mode,
        conditions,
        actions,
        validation_state: RuleValidationState::Valid,
        invalid_reason: None,
        created_at: 0,
        updated_at: 0,
    }
}

fn eval(
    doc: &Doc,
    field: FilterField,
    operator: FilterOperator,
    value: &str,
    case_sensitive: bool,
) -> bool {
    let compiled = CompiledFilterRuleSet::compile(&[rule(
        "m",
        1,
        FilterScope::All,
        FilterMatchMode::All,
        vec![cond(field, operator, value, case_sensitive)],
        read_action(true),
    )]);
    let planned = compiled.evaluate(&doc.ctx());
    let matched = !planned.matched_rule_ids.is_empty();
    if matched {
        assert_eq!(planned.mark_read, Some(true));
        assert_eq!(planned.matched_rule_ids, vec!["m".to_string()]);
    } else {
        assert!(planned.mark_read.is_none());
        assert!(planned.matched_rule_ids.is_empty());
    }
    matched
}

fn eval_scoped(
    doc: &Doc,
    scope: FilterScope,
    mode: FilterMatchMode,
    conditions: Vec<FilterCondition>,
) -> bool {
    let compiled =
        CompiledFilterRuleSet::compile(&[rule("s", 1, scope, mode, conditions, read_action(true))]);
    !compiled.evaluate(&doc.ctx()).matched_rule_ids.is_empty()
}

fn field_any(field: FilterField, doc: &Doc, mut pred: impl FnMut(&str) -> bool) -> bool {
    match field {
        FilterField::Title => pred(&doc.title),
        FilterField::Summary => pred(&doc.summary),
        FilterField::PlainText => pred(&doc.plain),
        FilterField::Author => pred(channel_text(doc, Slot::Author)),
        FilterField::Url => pred(channel_text(doc, Slot::Url)),
        FilterField::AnyText => SLOTS.iter().any(|slot| pred(channel_text(doc, *slot))),
    }
}

fn contains_text(raw: &str, needle: &str, case_sensitive: bool) -> bool {
    if case_sensitive {
        raw.contains(needle)
    } else {
        raw.to_lowercase().contains(&needle.to_lowercase())
    }
}

fn equals_text(raw: &str, needle: &str, case_sensitive: bool) -> bool {
    if case_sensitive {
        raw == needle
    } else {
        raw.to_lowercase() == needle.to_lowercase()
    }
}

fn edge_hit(raw: &str, needle: &str, case_sensitive: bool, edge: Edge) -> bool {
    if case_sensitive {
        return match edge {
            Edge::Start => raw.starts_with(needle),
            Edge::End => raw.ends_with(needle),
        };
    }
    let folded = raw.to_lowercase();
    let needle = needle.to_lowercase();
    match edge {
        Edge::Start => folded.starts_with(&needle),
        Edge::End => folded.ends_with(&needle),
    }
}

fn escape_regex(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if matches!(
            ch,
            '\\' | '.' | '+' | '*' | '?' | '(' | ')' | '|' | '[' | ']' | '{' | '}' | '^' | '$'
        ) {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

fn scripts() -> Vec<ScriptCase> {
    vec![
        ScriptCase {
            name: "ascii",
            full: "Alpha News Brief",
            full_folded: "alpha news brief",
            prefix: "Alpha",
            prefix_folded: "alpha",
            inner: "News",
            inner_folded: "news",
            suffix: "Brief",
            suffix_folded: "brief",
            absent: "MissingToken",
            extras: &["NEWS", "ALPHA", "BRIEF", "ALPHA NEWS BRIEF"],
        },
        ScriptCase {
            name: "latin",
            full: "Café Naïve Résumé",
            full_folded: "café naïve résumé",
            prefix: "Café",
            prefix_folded: "café",
            inner: "Naïve",
            inner_folded: "naïve",
            suffix: "Résumé",
            suffix_folded: "résumé",
            absent: "Øresund",
            extras: &["NAÏVE", "CAFÉ", "RÉSUMÉ", "CAFÉ NAÏVE RÉSUMÉ"],
        },
        ScriptCase {
            name: "cjk",
            full: "今日新闻摘要",
            full_folded: "今日新闻摘要",
            prefix: "今日",
            prefix_folded: "今日",
            inner: "新闻",
            inner_folded: "新闻",
            suffix: "摘要",
            suffix_folded: "摘要",
            absent: "火星",
            extras: &[],
        },
        ScriptCase {
            name: "emoji",
            full: EMOJI_FULL,
            full_folded: EMOJI_FULL,
            prefix: CRAB,
            prefix_folded: CRAB,
            inner: FAMILY,
            inner_folded: FAMILY,
            suffix: EXT_B,
            suffix_folded: EXT_B,
            absent: UNICORN,
            extras: &[MAN_WOMAN],
        },
    ]
}

fn assert_script_shape(script: &ScriptCase) {
    assert!(script.full.starts_with(script.prefix), "{}", script.name);
    assert!(script.full.ends_with(script.suffix), "{}", script.name);
    assert!(script.full.contains(script.inner), "{}", script.name);
    assert_ne!(script.prefix, script.inner, "{}", script.name);
    assert_ne!(script.suffix, script.inner, "{}", script.name);
    assert!(!script.full.starts_with(script.inner), "{}", script.name);
    assert!(!script.full.ends_with(script.inner), "{}", script.name);
    assert!(!script.full.contains(script.absent), "{}", script.name);
    assert_eq!(
        script.full.to_lowercase(),
        script.full_folded,
        "{}",
        script.name
    );
    assert_eq!(
        script.prefix.to_lowercase(),
        script.prefix_folded,
        "{}",
        script.name
    );
    assert_eq!(
        script.inner.to_lowercase(),
        script.inner_folded,
        "{}",
        script.name
    );
    assert_eq!(
        script.suffix.to_lowercase(),
        script.suffix_folded,
        "{}",
        script.name
    );
    if script.name == "emoji" {
        assert_eq!(script.full, format!("{CRAB}{FAMILY}{EXT_B}"));
        assert_eq!(script.prefix, CRAB);
        assert_eq!(script.inner, FAMILY);
        assert_eq!(script.suffix, EXT_B);
    }
}

fn needles_of(script: &ScriptCase) -> Vec<&str> {
    let mut out = vec![
        script.full,
        script.full_folded,
        script.prefix,
        script.prefix_folded,
        script.inner,
        script.inner_folded,
        script.suffix,
        script.suffix_folded,
        script.absent,
    ];
    out.extend_from_slice(script.extras);
    out.sort_unstable();
    out.dedup();
    out
}

fn edge_needles(script: &ScriptCase) -> Vec<&str> {
    let mut out = vec![
        script.prefix,
        script.prefix_folded,
        script.inner,
        script.inner_folded,
        script.suffix,
        script.suffix_folded,
        script.absent,
    ];
    out.sort_unstable();
    out.dedup();
    out
}

fn check_text_ops(field: FilterField, slot: Slot, script: &ScriptCase, needle: &str) {
    let doc = doc_slot(slot, script.full);
    assert_only_slot(&doc, slot, script.full);
    for case_sensitive in [false, true] {
        let occurs = field_any(field, &doc, |raw| {
            contains_text(raw, needle, case_sensitive)
        });
        let equals = field_any(field, &doc, |raw| equals_text(raw, needle, case_sensitive));
        let detail = format!(
            "field={field:?} slot={slot:?} script={} case={case_sensitive} needle={needle}",
            script.name
        );
        assert_eq!(
            eval(
                &doc,
                field,
                FilterOperator::Contains,
                needle,
                case_sensitive
            ),
            occurs,
            "contains {detail}"
        );
        assert_eq!(
            eval(
                &doc,
                field,
                FilterOperator::NotContains,
                needle,
                case_sensitive
            ),
            !occurs,
            "not-contains {detail}"
        );
        assert_eq!(
            eval(&doc, field, FilterOperator::Equals, needle, case_sensitive),
            equals,
            "equals {detail}"
        );
        let pattern = escape_regex(needle);
        assert_eq!(
            eval(
                &doc,
                field,
                FilterOperator::MatchesRegex,
                &pattern,
                case_sensitive
            ),
            occurs,
            "regex {detail}"
        );
        assert_eq!(
            eval(
                &doc,
                field,
                FilterOperator::NotMatchesRegex,
                &pattern,
                case_sensitive
            ),
            !occurs,
            "not-regex {detail}"
        );
    }
}

fn check_edges(field: FilterField, slot: Slot, script: &ScriptCase) {
    let doc = doc_slot(slot, script.full);
    assert_only_slot(&doc, slot, script.full);
    for needle in edge_needles(script) {
        for case_sensitive in [false, true] {
            let start = field_any(field, &doc, |raw| {
                edge_hit(raw, needle, case_sensitive, Edge::Start)
            });
            let end = field_any(field, &doc, |raw| {
                edge_hit(raw, needle, case_sensitive, Edge::End)
            });
            let prefix = format!("^{}", escape_regex(needle));
            let suffix = format!("{}$", escape_regex(needle));
            let detail = format!(
                "field={field:?} slot={slot:?} script={} case={case_sensitive} needle={needle}",
                script.name
            );
            assert_eq!(
                eval(
                    &doc,
                    field,
                    FilterOperator::MatchesRegex,
                    &prefix,
                    case_sensitive
                ),
                start,
                "prefix {detail}"
            );
            assert_eq!(
                eval(
                    &doc,
                    field,
                    FilterOperator::NotMatchesRegex,
                    &prefix,
                    case_sensitive
                ),
                !start,
                "not-prefix {detail}"
            );
            assert_eq!(
                eval(
                    &doc,
                    field,
                    FilterOperator::MatchesRegex,
                    &suffix,
                    case_sensitive
                ),
                end,
                "suffix {detail}"
            );
            assert_eq!(
                eval(
                    &doc,
                    field,
                    FilterOperator::NotMatchesRegex,
                    &suffix,
                    case_sensitive
                ),
                !end,
                "not-suffix {detail}"
            );
        }
    }
}

fn assert_field_isolation() {
    let doc = doc_slot(Slot::Title, "Alpha News Brief");
    assert!(eval(
        &doc,
        FilterField::Title,
        FilterOperator::Contains,
        "News",
        true
    ));
    assert!(!eval(
        &doc,
        FilterField::Title,
        FilterOperator::Contains,
        "news",
        true
    ));
    assert!(eval(
        &doc,
        FilterField::Title,
        FilterOperator::Contains,
        "news",
        false
    ));
    assert!(!eval(
        &doc,
        FilterField::Summary,
        FilterOperator::Contains,
        "News",
        true
    ));
    assert!(!eval(
        &doc,
        FilterField::PlainText,
        FilterOperator::Contains,
        "News",
        true
    ));
    assert!(!eval(
        &doc,
        FilterField::Author,
        FilterOperator::Contains,
        "News",
        true
    ));
    assert!(!eval(
        &doc,
        FilterField::Url,
        FilterOperator::Contains,
        "News",
        true
    ));
    assert!(eval(
        &doc,
        FilterField::AnyText,
        FilterOperator::Contains,
        "News",
        true
    ));
    assert!(eval(
        &doc,
        FilterField::Title,
        FilterOperator::Equals,
        "Alpha News Brief",
        true
    ));
    assert!(!eval(
        &doc,
        FilterField::Title,
        FilterOperator::Equals,
        "alpha news brief",
        true
    ));
    assert!(eval(
        &doc,
        FilterField::Title,
        FilterOperator::Equals,
        "alpha news brief",
        false
    ));

    let cjk = doc_slot(Slot::Summary, "今日新闻摘要");
    assert!(eval(
        &cjk,
        FilterField::Summary,
        FilterOperator::Contains,
        "新闻",
        true
    ));
    assert!(!eval(
        &cjk,
        FilterField::Title,
        FilterOperator::Contains,
        "新闻",
        true
    ));
    assert!(eval(
        &cjk,
        FilterField::AnyText,
        FilterOperator::Contains,
        "新闻",
        false
    ));

    let emoji = doc_slot(Slot::Plain, EMOJI_FULL);
    assert!(eval(
        &emoji,
        FilterField::PlainText,
        FilterOperator::Contains,
        FAMILY,
        true
    ));
    assert!(eval(
        &emoji,
        FilterField::PlainText,
        FilterOperator::Contains,
        FAMILY,
        false
    ));
    assert!(!eval(
        &emoji,
        FilterField::Title,
        FilterOperator::Contains,
        FAMILY,
        false
    ));
}

#[test]
fn m2_rules_field_operator_case_script_matrix() {
    let table = scripts();
    assert_eq!(table.len(), 4);
    assert_eq!(FIELDS.len(), 6);
    for script in &table {
        assert_script_shape(script);
    }
    assert_field_isolation();
    for &field in &FIELDS {
        for slot in slots_for(field) {
            match slot_of(field) {
                Some(expected) => assert_eq!(slot, expected),
                None => assert_eq!(field, FilterField::AnyText),
            }
            for script in &table {
                for needle in needles_of(script) {
                    check_text_ops(field, slot, script, needle);
                }
                check_edges(field, slot, script);
            }
        }
    }
}

#[test]
fn m2_rules_blank_needle_never_matches() {
    for blank in ["   ", "\t", "\n", " \t\n "] {
        for &field in &FIELDS {
            for slot in slots_for(field) {
                let doc = doc_slot(slot, blank);
                assert_only_slot(&doc, slot, blank);
                for &operator in &OPERATORS {
                    for case_sensitive in [false, true] {
                        assert!(
                            !eval(&doc, field, operator, blank, case_sensitive),
                            "blank field={field:?} op={operator:?} slot={slot:?} case={case_sensitive}"
                        );
                    }
                }
            }
        }
    }
}

const DOMAIN_CASES: &[DomainCase] = &[
    DomainCase {
        raw: "https://example.com/posts/1",
        needle: "example.com",
        matches: true,
    },
    DomainCase {
        raw: "https://sub.example.com/posts/1",
        needle: "example.com",
        matches: true,
    },
    DomainCase {
        raw: "https://a.b.example.com/x",
        needle: "example.com",
        matches: true,
    },
    DomainCase {
        raw: "https://www.example.com/",
        needle: "example.com",
        matches: true,
    },
    DomainCase {
        raw: "http://SUB.Example.COM:8443/a",
        needle: "Example.COM",
        matches: true,
    },
    DomainCase {
        raw: "https://example.com.",
        needle: "example.com",
        matches: true,
    },
    DomainCase {
        raw: "https://example.com/path",
        needle: "  example.com  ",
        matches: true,
    },
    DomainCase {
        raw: "https://evil-example.com/page",
        needle: "example.com",
        matches: false,
    },
    DomainCase {
        raw: "https://notexample.com/page",
        needle: "example.com",
        matches: false,
    },
    DomainCase {
        raw: "https://example.com.evil.com/page",
        needle: "example.com",
        matches: false,
    },
    DomainCase {
        raw: "https://evil.com/example.com",
        needle: "example.com",
        matches: false,
    },
    DomainCase {
        raw: "example.com/relative",
        needle: "example.com",
        matches: false,
    },
    DomainCase {
        raw: "",
        needle: "example.com",
        matches: false,
    },
    DomainCase {
        raw: "https://example.com/path",
        needle: "com",
        matches: true,
    },
    DomainCase {
        raw: "https://news.ycombinator.com/item",
        needle: "news.ycombinator.com",
        matches: true,
    },
    DomainCase {
        raw: "https://foo.news.ycombinator.com/",
        needle: "news.ycombinator.com",
        matches: true,
    },
    DomainCase {
        raw: "https://evil-ycombinator.com/",
        needle: "ycombinator.com",
        matches: false,
    },
    DomainCase {
        raw: "https://news.ycombinator.com/",
        needle: "ycombinator.com",
        matches: true,
    },
    DomainCase {
        raw: "https://notnews.ycombinator.com/",
        needle: "news.ycombinator.com",
        matches: false,
    },
    DomainCase {
        raw: "https://user:pass@sub.example.com/a",
        needle: "example.com",
        matches: true,
    },
    DomainCase {
        raw: "https://example.com/path",
        needle: ".",
        matches: false,
    },
    DomainCase {
        raw: "Visit example.com today",
        needle: "example.com",
        matches: false,
    },
];

#[test]
fn m2_rules_domain_is_every_field_and_case_flag() {
    for case in DOMAIN_CASES {
        for case_sensitive in [false, true] {
            for &field in &FIELDS {
                for slot in slots_for(field) {
                    if let Some(expected) = slot_of(field) {
                        assert_eq!(slot, expected);
                    }
                    let doc = doc_slot(slot, case.raw);
                    assert_only_slot(&doc, slot, case.raw);
                    assert_eq!(
                        eval(
                            &doc,
                            field,
                            FilterOperator::DomainIs,
                            case.needle,
                            case_sensitive
                        ),
                        case.matches,
                        "domain field={field:?} slot={slot:?} case={case_sensitive} raw={} needle={}",
                        case.raw,
                        case.needle
                    );
                }
            }
        }
    }
}

#[test]
fn m2_rules_match_mode_all_vs_any() {
    let rich = Doc {
        document_id: "doc-mode".into(),
        source_id: Some("src-matrix".into()),
        folder: Some("News".into()),
        url: Some("https://sub.example.com/x".into()),
        title: "Alpha story".into(),
        summary: "今日新闻".into(),
        plain: EMOJI_FULL.into(),
        author: Some("Ada".into()),
    };
    let all_conds = vec![
        cond(FilterField::Title, FilterOperator::Contains, "Alpha", true),
        cond(
            FilterField::Summary,
            FilterOperator::Contains,
            "新闻",
            false,
        ),
        cond(
            FilterField::PlainText,
            FilterOperator::Contains,
            FAMILY,
            true,
        ),
        cond(FilterField::Author, FilterOperator::Equals, "Ada", true),
        cond(
            FilterField::Url,
            FilterOperator::DomainIs,
            "example.com",
            true,
        ),
    ];
    assert!(eval_scoped(
        &rich,
        FilterScope::All,
        FilterMatchMode::All,
        all_conds.clone()
    ));
    assert!(eval_scoped(
        &rich,
        FilterScope::All,
        FilterMatchMode::Any,
        all_conds
    ));

    let title_only = doc_slot(Slot::Title, "Alpha only");
    let pair = vec![
        cond(FilterField::Title, FilterOperator::Contains, "Alpha", true),
        cond(FilterField::Summary, FilterOperator::Contains, "新闻", true),
    ];
    assert!(!eval_scoped(
        &title_only,
        FilterScope::All,
        FilterMatchMode::All,
        pair.clone()
    ));
    assert!(eval_scoped(
        &title_only,
        FilterScope::All,
        FilterMatchMode::Any,
        pair
    ));

    let none = Doc {
        document_id: "doc-mode".into(),
        source_id: Some("src-matrix".into()),
        folder: Some("News".into()),
        url: Some("https://evil-example.com/x".into()),
        title: "Other".into(),
        summary: "none".into(),
        plain: "none".into(),
        author: Some("No".into()),
    };
    let mixed = vec![
        cond(FilterField::Title, FilterOperator::Contains, "Alpha", true),
        cond(
            FilterField::PlainText,
            FilterOperator::Contains,
            FAMILY,
            false,
        ),
        cond(
            FilterField::Url,
            FilterOperator::DomainIs,
            "example.com",
            false,
        ),
    ];
    assert!(!eval_scoped(
        &none,
        FilterScope::All,
        FilterMatchMode::All,
        mixed.clone()
    ));
    assert!(!eval_scoped(
        &none,
        FilterScope::All,
        FilterMatchMode::Any,
        mixed
    ));

    let contradict = vec![
        cond(FilterField::Title, FilterOperator::Contains, "Alpha", true),
        cond(
            FilterField::Title,
            FilterOperator::NotContains,
            "Alpha",
            true,
        ),
    ];
    assert!(!eval_scoped(
        &rich,
        FilterScope::All,
        FilterMatchMode::All,
        contradict.clone()
    ));
    assert!(eval_scoped(
        &rich,
        FilterScope::All,
        FilterMatchMode::Any,
        contradict
    ));

    assert!(!eval_scoped(
        &rich,
        FilterScope::All,
        FilterMatchMode::All,
        Vec::new()
    ));
    assert!(!eval_scoped(
        &rich,
        FilterScope::All,
        FilterMatchMode::Any,
        Vec::new()
    ));
}

#[test]
fn m2_rules_scope_folder_source_and_host_are_distinct() {
    let mut doc = doc_slot(Slot::Title, "Hello");
    doc.summary = "A summary".into();
    doc.plain = "Body".into();
    doc.author = Some("Ada".into());
    doc.url = Some("https://news.example.com/story".into());
    doc.folder = Some("News".into());
    doc.source_id = Some("src-matrix".into());
    let hello = vec![cond(
        FilterField::Title,
        FilterOperator::Contains,
        "Hello",
        true,
    )];
    let domain = vec![cond(
        FilterField::Url,
        FilterOperator::DomainIs,
        "example.com",
        true,
    )];

    assert!(eval_scoped(
        &doc,
        FilterScope::All,
        FilterMatchMode::All,
        hello.clone()
    ));
    assert!(eval_scoped(
        &doc,
        FilterScope::Folder {
            folder: "News".into(),
        },
        FilterMatchMode::All,
        hello.clone()
    ));
    for folder in ["news", " News", "News ", "ニュース"] {
        assert!(
            !eval_scoped(
                &doc,
                FilterScope::Folder {
                    folder: folder.into(),
                },
                FilterMatchMode::Any,
                hello.clone()
            ),
            "folder {folder:?} must not match News"
        );
    }
    doc.folder = None;
    assert!(!eval_scoped(
        &doc,
        FilterScope::Folder {
            folder: "News".into(),
        },
        FilterMatchMode::All,
        hello.clone()
    ));
    doc.folder = Some("ニュース".into());
    assert!(eval_scoped(
        &doc,
        FilterScope::Folder {
            folder: "ニュース".into(),
        },
        FilterMatchMode::All,
        hello.clone()
    ));
    assert!(!eval_scoped(
        &doc,
        FilterScope::Folder {
            folder: "ニュー".into(),
        },
        FilterMatchMode::Any,
        hello.clone()
    ));
    doc.folder = Some("News".into());

    assert!(eval_scoped(
        &doc,
        FilterScope::Sources {
            source_ids: vec!["src-other".into(), "src-matrix".into()],
        },
        FilterMatchMode::All,
        hello.clone()
    ));
    for source in ["src-mat", "src-matrix-2", "SRC-matrix", "news.example.com"] {
        doc.source_id = Some("src-matrix".into());
        assert!(
            !eval_scoped(
                &doc,
                FilterScope::Sources {
                    source_ids: vec![source.into()],
                },
                FilterMatchMode::Any,
                hello.clone()
            ),
            "source {source} must not match src-matrix"
        );
    }
    doc.source_id = None;
    assert!(!eval_scoped(
        &doc,
        FilterScope::Sources {
            source_ids: vec!["src-matrix".into()],
        },
        FilterMatchMode::All,
        hello.clone()
    ));
    doc.source_id = Some("src-新闻".into());
    assert!(eval_scoped(
        &doc,
        FilterScope::Sources {
            source_ids: vec!["src-新闻".into()],
        },
        FilterMatchMode::All,
        hello.clone()
    ));
    assert!(!eval_scoped(
        &doc,
        FilterScope::Sources {
            source_ids: vec!["src-新".into()],
        },
        FilterMatchMode::Any,
        hello.clone()
    ));

    doc.source_id = Some("src-matrix".into());
    assert!(eval_scoped(
        &doc,
        FilterScope::All,
        FilterMatchMode::All,
        domain.clone()
    ));
    assert!(eval_scoped(
        &doc,
        FilterScope::Sources {
            source_ids: vec!["src-matrix".into()],
        },
        FilterMatchMode::All,
        domain.clone()
    ));
    assert!(!eval_scoped(
        &doc,
        FilterScope::Sources {
            source_ids: vec!["other".into()],
        },
        FilterMatchMode::Any,
        domain
    ));
    doc.source_id = Some("news.example.com".into());
    assert!(eval_scoped(
        &doc,
        FilterScope::Sources {
            source_ids: vec!["news.example.com".into()],
        },
        FilterMatchMode::All,
        hello.clone()
    ));
    doc.source_id = Some("sub.news.example.com".into());
    assert!(
        !eval_scoped(
            &doc,
            FilterScope::Sources {
                source_ids: vec!["news.example.com".into()],
            },
            FilterMatchMode::Any,
            hello
        ),
        "source scope is exact id equality, not a domain suffix"
    );
}

fn boundary_text(offset: usize, glyph: char) -> String {
    assert!(offset >= 4);
    let mut text = String::with_capacity(offset + glyph.len_utf8() + 4);
    text.push_str("KEEP");
    text.push_str(&"x".repeat(offset - 4));
    assert_eq!(text.len(), offset);
    text.push(glyph);
    text.push_str("TAIL");
    text
}

fn assert_haystack(slot: Slot, text: &str, keep: bool, glyph: &str, glyph_on: bool, tail: bool) {
    let doc = doc_slot(slot, text);
    for field in fields_for_slot(slot) {
        for case_sensitive in [false, true] {
            let detail = format!("field={field:?} slot={slot:?} case={case_sensitive}");
            assert_eq!(
                eval(
                    &doc,
                    field,
                    FilterOperator::Contains,
                    "KEEP",
                    case_sensitive
                ),
                keep,
                "KEEP {detail}"
            );
            assert_eq!(
                eval(&doc, field, FilterOperator::Contains, glyph, case_sensitive),
                glyph_on,
                "glyph {detail}"
            );
            assert_eq!(
                eval(
                    &doc,
                    field,
                    FilterOperator::NotContains,
                    glyph,
                    case_sensitive
                ),
                !glyph_on,
                "not glyph {detail}"
            );
            assert_eq!(
                eval(
                    &doc,
                    field,
                    FilterOperator::Contains,
                    "TAIL",
                    case_sensitive
                ),
                tail,
                "TAIL {detail}"
            );
            assert_eq!(
                eval(
                    &doc,
                    field,
                    FilterOperator::MatchesRegex,
                    glyph,
                    case_sensitive
                ),
                glyph_on,
                "regex glyph {detail}"
            );
            assert_eq!(
                eval(
                    &doc,
                    field,
                    FilterOperator::NotMatchesRegex,
                    glyph,
                    case_sensitive
                ),
                !glyph_on,
                "not-regex glyph {detail}"
            );
        }
    }
}

#[test]
fn m2_rules_utf8_boundary_haystack_never_panics() {
    assert_eq!(MAX_EVAL_TEXT_BYTES, 65_536);
    let glyphs = ['\u{1F980}', '\u{2070E}', '\u{6D4B}'];
    for glyph in glyphs {
        let glyph_s = glyph.to_string();
        for offset in 65_532..65_540 {
            let text = boundary_text(offset, glyph);
            let glyph_on = offset + glyph.len_utf8() <= MAX_EVAL_TEXT_BYTES;
            let tail = offset + glyph.len_utf8() + 4 <= MAX_EVAL_TEXT_BYTES;
            for slot in SLOTS {
                assert_haystack(slot, &text, true, &glyph_s, glyph_on, tail);
            }
        }
        let mut leading = String::new();
        leading.push(glyph);
        leading.push_str(&"x".repeat(MAX_EVAL_TEXT_BYTES));
        leading.push_str("TAIL");
        for slot in SLOTS {
            assert_haystack(slot, &leading, false, &glyph_s, true, false);
        }
    }

    let mut end_marker = "x".repeat(MAX_EVAL_TEXT_BYTES - 3);
    end_marker.push_str("END");
    end_marker.push_str("PAST");
    for slot in SLOTS {
        let doc = doc_slot(slot, &end_marker);
        for field in fields_for_slot(slot) {
            assert!(eval(&doc, field, FilterOperator::Contains, "END", true));
            assert!(!eval(&doc, field, FilterOperator::Contains, "PAST", false));
            assert!(eval(
                &doc,
                field,
                FilterOperator::MatchesRegex,
                "END$",
                true
            ));
            assert!(!eval(
                &doc,
                field,
                FilterOperator::MatchesRegex,
                "PAST$",
                false
            ));
        }
    }

    for start in [65_532_usize, 65_533] {
        let mut text = "x".repeat(start);
        text.push('\u{1F980}');
        text.push('\u{2070E}');
        text.push_str("TAIL");
        let crab_on = start + 4 <= MAX_EVAL_TEXT_BYTES;
        let ext_on = start + 8 <= MAX_EVAL_TEXT_BYTES;
        for slot in [Slot::Plain, Slot::Title] {
            let doc = doc_slot(slot, &text);
            for field in fields_for_slot(slot) {
                assert_eq!(
                    eval(&doc, field, FilterOperator::Contains, CRAB, true),
                    crab_on,
                    "adjacent crab start={start} field={field:?}"
                );
                assert_eq!(
                    eval(&doc, field, FilterOperator::Contains, EXT_B, false),
                    ext_on,
                    "adjacent ext start={start} field={field:?}"
                );
                assert!(!eval(&doc, field, FilterOperator::Contains, "TAIL", true));
                assert_eq!(
                    eval(&doc, field, FilterOperator::MatchesRegex, CRAB, false),
                    crab_on
                );
                assert_eq!(
                    eval(&doc, field, FilterOperator::MatchesRegex, EXT_B, true),
                    ext_on
                );
            }
        }
    }

    let huge = boundary_text(65_533, '\u{1F980}');
    let doc = doc_slot(Slot::Plain, &huge);
    assert!(!eval(
        &doc,
        FilterField::PlainText,
        FilterOperator::DomainIs,
        "example.com",
        true
    ));
    assert!(!eval(
        &doc,
        FilterField::AnyText,
        FilterOperator::DomainIs,
        "example.com",
        false
    ));
}

struct StateCmd {
    is_read: Option<bool>,
    is_starred: Option<bool>,
    read_later: Option<bool>,
    rule_id: Option<String>,
}

struct ViewCmd {
    mode: Option<ViewMode>,
    rule_id: Option<String>,
}

fn take_state(commands: &[DomainCommand], doc_id: &str) -> Option<StateCmd> {
    let mut found = None;
    for command in commands {
        match command {
            DomainCommand::SetDocumentState {
                document_id,
                is_read,
                is_starred,
                read_later,
                progress_observed_at,
                cursor,
                rule_id,
            } => {
                assert_eq!(document_id, doc_id);
                assert!(progress_observed_at.is_none());
                assert!(cursor.is_none());
                assert!(found.is_none(), "duplicate state command");
                found = Some(StateCmd {
                    is_read: *is_read,
                    is_starred: *is_starred,
                    read_later: *read_later,
                    rule_id: rule_id.clone(),
                });
            }
            DomainCommand::SetDocumentViewMode { .. } => {}
            other => panic!("unexpected command {other:?}"),
        }
    }
    found
}

fn take_view(commands: &[DomainCommand], doc_id: &str) -> Option<ViewCmd> {
    let mut found = None;
    for command in commands {
        match command {
            DomainCommand::SetDocumentViewMode {
                document_id,
                view_mode_override,
                rule_id,
            } => {
                assert_eq!(document_id, doc_id);
                assert!(found.is_none(), "duplicate view command");
                found = Some(ViewCmd {
                    mode: *view_mode_override,
                    rule_id: rule_id.clone(),
                });
            }
            DomainCommand::SetDocumentState { .. } => {}
            other => panic!("unexpected command {other:?}"),
        }
    }
    found
}

type ExpectedStateTuple<'a> = (Option<bool>, Option<bool>, Option<bool>, &'a str);

fn assert_commands(
    commands: &[DomainCommand],
    doc_id: &str,
    state: Option<ExpectedStateTuple<'_>>,
    view: Option<(ViewMode, &str)>,
) {
    let got_state = take_state(commands, doc_id);
    let got_view = take_view(commands, doc_id);
    match state {
        None => assert!(got_state.is_none(), "unexpected state command"),
        Some((is_read, is_starred, read_later, rule_id)) => {
            let got = got_state.expect("missing state command");
            assert_eq!(got.is_read, is_read);
            assert_eq!(got.is_starred, is_starred);
            assert_eq!(got.read_later, read_later);
            assert_eq!(got.rule_id.as_deref(), Some(rule_id));
        }
    }
    match view {
        None => assert!(got_view.is_none(), "unexpected view command"),
        Some((mode, rule_id)) => {
            let got = got_view.expect("missing view command");
            assert_eq!(got.mode, Some(mode));
            assert_eq!(got.rule_id.as_deref(), Some(rule_id));
        }
    }
    let expected_len = usize::from(state.is_some()) + usize::from(view.is_some());
    assert_eq!(commands.len(), expected_len);
}

fn hello_rule(id: &str, priority: i32, actions: FilterRuleActions) -> FilterRule {
    rule(
        id,
        priority,
        FilterScope::All,
        FilterMatchMode::All,
        vec![cond(
            FilterField::Title,
            FilterOperator::Contains,
            "Hello",
            true,
        )],
        actions,
    )
}

fn plan_doc() -> Doc {
    let mut doc = doc_slot(Slot::Title, "Hello");
    doc.document_id = "doc-plan".into();
    doc
}

fn actions(
    mark_read: Option<bool>,
    star: Option<bool>,
    read_later: Option<bool>,
    view: Option<ViewMode>,
) -> FilterRuleActions {
    FilterRuleActions {
        mark_read,
        star,
        read_later,
        override_view_mode: view,
    }
}

#[test]
fn m2_rules_priority_conflict_and_planner_diff() {
    let doc = plan_doc();
    let split = CompiledFilterRuleSet::compile(&[
        hello_rule("state-low", 10, read_action(true)),
        hello_rule(
            "view-high",
            50,
            actions(None, None, None, Some(ViewMode::Media)),
        ),
    ]);
    let planned = split.evaluate(&doc.ctx());
    assert_eq!(
        planned.matched_rule_ids,
        vec!["view-high".to_string(), "state-low".to_string()]
    );
    assert_eq!(planned.mark_read, Some(true));
    assert!(planned.star.is_none());
    assert!(planned.read_later.is_none());
    assert_eq!(planned.override_view_mode, Some(ViewMode::Media));
    assert_eq!(planned.winning_state_rule_id.as_deref(), Some("state-low"));
    assert_eq!(planned.winning_view_rule_id.as_deref(), Some("view-high"));
    let ingest = plan_ingest_rule_commands(&split, &doc.ctx());
    assert_commands(
        &ingest,
        "doc-plan",
        Some((Some(true), None, None, "state-low")),
        Some((ViewMode::Media, "view-high")),
    );
    let same = plan_manual_rule_commands(
        &split,
        &doc.ctx(),
        true,
        false,
        false,
        Some(ViewMode::Media),
    );
    assert_commands(&same, "doc-plan", None, None);
    let changed = plan_manual_rule_commands(
        &split,
        &doc.ctx(),
        false,
        false,
        false,
        Some(ViewMode::Article),
    );
    assert_commands(
        &changed,
        "doc-plan",
        Some((Some(true), None, None, "state-low")),
        Some((ViewMode::Media, "view-high")),
    );

    let conflict = CompiledFilterRuleSet::compile(&[
        hello_rule(
            "P2",
            10,
            actions(Some(true), Some(false), Some(true), Some(ViewMode::Media)),
        ),
        hello_rule(
            "P1",
            30,
            actions(Some(false), Some(true), None, Some(ViewMode::Gallery)),
        ),
    ]);
    let planned = conflict.evaluate(&doc.ctx());
    assert_eq!(
        planned.matched_rule_ids,
        vec!["P1".to_string(), "P2".to_string()]
    );
    assert_eq!(planned.mark_read, Some(false));
    assert_eq!(planned.star, Some(true));
    assert_eq!(planned.read_later, Some(true));
    assert_eq!(planned.override_view_mode, Some(ViewMode::Gallery));
    assert_eq!(planned.winning_state_rule_id.as_deref(), Some("P1"));
    assert_eq!(planned.winning_view_rule_id.as_deref(), Some("P1"));
    let ingest = plan_ingest_rule_commands(&conflict, &doc.ctx());
    assert_commands(
        &ingest,
        "doc-plan",
        Some((None, Some(true), Some(true), "P1")),
        Some((ViewMode::Gallery, "P1")),
    );
    let unchanged = plan_manual_rule_commands(
        &conflict,
        &doc.ctx(),
        false,
        true,
        true,
        Some(ViewMode::Gallery),
    );
    assert_commands(&unchanged, "doc-plan", None, None);
    let manual = plan_manual_rule_commands(
        &conflict,
        &doc.ctx(),
        true,
        false,
        false,
        Some(ViewMode::Media),
    );
    assert_commands(
        &manual,
        "doc-plan",
        Some((Some(false), Some(true), Some(true), "P1")),
        Some((ViewMode::Gallery, "P1")),
    );
    let star_only = plan_manual_rule_commands(
        &conflict,
        &doc.ctx(),
        false,
        false,
        true,
        Some(ViewMode::Gallery),
    );
    assert_commands(
        &star_only,
        "doc-plan",
        Some((None, Some(true), None, "P1")),
        None,
    );

    let unread_only =
        CompiledFilterRuleSet::compile(&[hello_rule("unread", 3, read_action(false))]);
    assert_eq!(unread_only.evaluate(&doc.ctx()).mark_read, Some(false));
    assert!(plan_ingest_rule_commands(&unread_only, &doc.ctx()).is_empty());
    let clear = plan_manual_rule_commands(&unread_only, &doc.ctx(), true, false, false, None);
    assert_commands(
        &clear,
        "doc-plan",
        Some((Some(false), None, None, "unread")),
        None,
    );
    assert!(
        plan_manual_rule_commands(&unread_only, &doc.ctx(), false, true, true, None).is_empty()
    );

    let unstar = CompiledFilterRuleSet::compile(&[hello_rule(
        "unstar",
        4,
        actions(None, Some(false), None, None),
    )]);
    let ingest = plan_ingest_rule_commands(&unstar, &doc.ctx());
    assert_commands(
        &ingest,
        "doc-plan",
        Some((None, Some(false), None, "unstar")),
        None,
    );
    assert!(plan_manual_rule_commands(&unstar, &doc.ctx(), false, false, false, None).is_empty());
    let star_diff = plan_manual_rule_commands(&unstar, &doc.ctx(), false, true, false, None);
    assert_commands(
        &star_diff,
        "doc-plan",
        Some((None, Some(false), None, "unstar")),
        None,
    );

    let mut miss = plan_doc();
    miss.title = "Nope".into();
    assert!(plan_ingest_rule_commands(&conflict, &miss.ctx()).is_empty());
    assert!(plan_manual_rule_commands(
        &conflict,
        &miss.ctx(),
        true,
        true,
        true,
        Some(ViewMode::Social)
    )
    .is_empty());

    let ignored = CompiledFilterRuleSet::compile(&[
        rule(
            "miss",
            100,
            FilterScope::All,
            FilterMatchMode::All,
            vec![cond(
                FilterField::Title,
                FilterOperator::Contains,
                "NOPE",
                true,
            )],
            actions(Some(false), None, None, Some(ViewMode::Social)),
        ),
        hello_rule(
            "hit",
            1,
            actions(Some(true), None, None, Some(ViewMode::Gallery)),
        ),
    ]);
    let planned = ignored.evaluate(&doc.ctx());
    assert_eq!(planned.matched_rule_ids, vec!["hit".to_string()]);
    assert_eq!(planned.mark_read, Some(true));
    assert_eq!(planned.override_view_mode, Some(ViewMode::Gallery));
    assert_eq!(planned.winning_state_rule_id.as_deref(), Some("hit"));
    assert_eq!(planned.winning_view_rule_id.as_deref(), Some("hit"));

    let tie = CompiledFilterRuleSet::compile(&[
        hello_rule(
            "2",
            7,
            actions(Some(false), None, None, Some(ViewMode::Social)),
        ),
        hello_rule(
            "10",
            7,
            actions(Some(true), None, None, Some(ViewMode::Briefing)),
        ),
    ]);
    let planned = tie.evaluate(&doc.ctx());
    assert_eq!(
        planned.matched_rule_ids,
        vec!["10".to_string(), "2".to_string()]
    );
    assert_eq!(planned.mark_read, Some(true));
    assert_eq!(planned.override_view_mode, Some(ViewMode::Briefing));
    assert_eq!(planned.winning_state_rule_id.as_deref(), Some("10"));
    assert_eq!(planned.winning_view_rule_id.as_deref(), Some("10"));

    let extremes = CompiledFilterRuleSet::compile(&[
        hello_rule("min", i32::MIN, read_action(false)),
        hello_rule("max", i32::MAX, read_action(true)),
    ]);
    let planned = extremes.evaluate(&doc.ctx());
    assert_eq!(
        planned.matched_rule_ids,
        vec!["max".to_string(), "min".to_string()]
    );
    assert_eq!(planned.mark_read, Some(true));
    assert_eq!(planned.winning_state_rule_id.as_deref(), Some("max"));

    let negatives = CompiledFilterRuleSet::compile(&[
        hello_rule("neg-low", -10, actions(None, Some(true), None, None)),
        hello_rule("neg-high", -1, actions(None, Some(false), None, None)),
    ]);
    let planned = negatives.evaluate(&doc.ctx());
    assert_eq!(planned.star, Some(false));
    assert_eq!(planned.winning_state_rule_id.as_deref(), Some("neg-high"));
    assert_eq!(
        planned.matched_rule_ids,
        vec!["neg-high".to_string(), "neg-low".to_string()]
    );

    let mut capped = Vec::new();
    capped.push(hello_rule(
        "zzzz-low",
        4,
        actions(None, Some(true), None, None),
    ));
    for index in (0..MAX_RULES_PER_USER).rev() {
        capped.push(hello_rule(&format!("k{index:04}"), 5, read_action(true)));
    }
    capped.push(hello_rule(
        "aaaa-high",
        9,
        actions(None, None, Some(true), None),
    ));
    assert_eq!(capped.len(), MAX_RULES_PER_USER + 2);
    let planned = CompiledFilterRuleSet::compile(&capped).evaluate(&doc.ctx());
    assert_eq!(planned.matched_rule_ids.len(), MAX_RULES_PER_USER);
    assert_eq!(planned.matched_rule_ids[0], "aaaa-high");
    assert!(planned.matched_rule_ids.iter().any(|id| id == "k0126"));
    assert!(!planned.matched_rule_ids.iter().any(|id| id == "k0127"));
    assert!(!planned.matched_rule_ids.iter().any(|id| id == "zzzz-low"));
    assert_eq!(planned.read_later, Some(true));
    assert_eq!(planned.mark_read, Some(true));
    assert!(planned.star.is_none());
    assert_eq!(planned.winning_state_rule_id.as_deref(), Some("aaaa-high"));
}

#[test]
fn m2_rules_regex_bounds_unicode_and_literals() {
    assert_eq!(
        build_safe_regex("", true).unwrap_err().code(),
        ErrorCode::ValidationFailed
    );
    assert_eq!(
        build_safe_regex(&"a".repeat(513), false)
            .unwrap_err()
            .code(),
        ErrorCode::ValidationFailed
    );
    assert!(build_safe_regex(&"a".repeat(512), true).is_ok());
    assert_eq!(
        build_safe_regex("[", true).unwrap_err().code(),
        ErrorCode::ValidationFailed
    );
    assert_eq!(
        build_safe_regex("a{100000}", true).unwrap_err().code(),
        ErrorCode::ValidationFailed
    );

    let folded = build_safe_regex("Café", false).unwrap();
    assert!(folded.is_match("café"));
    assert!(folded.is_match("CAFÉ"));
    let exact = build_safe_regex("Café", true).unwrap();
    assert!(exact.is_match("Café"));
    assert!(!exact.is_match("café"));
    let cjk = build_safe_regex("新闻", true).unwrap();
    assert!(cjk.is_match("今日新闻"));
    assert!(!cjk.is_match("今日"));
    assert!(build_safe_regex("新闻", false)
        .unwrap()
        .is_match("今日新闻"));
    assert!(build_safe_regex(FAMILY, true).unwrap().is_match(EMOJI_FULL));
    assert!(build_safe_regex(FAMILY, false).unwrap().is_match(FAMILY));
    assert!(!build_safe_regex(UNICORN, true)
        .unwrap()
        .is_match(EMOJI_FULL));

    let hay = "literal a+b and z{2} end";
    let doc = doc_slot(Slot::Plain, hay);
    assert!(eval(
        &doc,
        FilterField::PlainText,
        FilterOperator::Contains,
        "a+b",
        true
    ));
    assert!(eval(
        &doc,
        FilterField::PlainText,
        FilterOperator::MatchesRegex,
        &escape_regex("a+b"),
        true
    ));
    assert!(!build_safe_regex("a+b", true).unwrap().is_match(hay));
    assert!(build_safe_regex(&escape_regex("a+b"), true)
        .unwrap()
        .is_match(hay));
    assert!(eval(
        &doc,
        FilterField::PlainText,
        FilterOperator::MatchesRegex,
        &escape_regex("z{2}"),
        false
    ));
    assert!(!build_safe_regex("z{2}", true).unwrap().is_match(hay));

    let bomb = rule(
        "bomb",
        100,
        FilterScope::All,
        FilterMatchMode::All,
        vec![cond(
            FilterField::PlainText,
            FilterOperator::MatchesRegex,
            "a{100000}",
            true,
        )],
        read_action(true),
    );
    let sibling = rule(
        "ok",
        1,
        FilterScope::All,
        FilterMatchMode::All,
        vec![cond(
            FilterField::Title,
            FilterOperator::Contains,
            "Hello",
            false,
        )],
        actions(None, Some(true), None, None),
    );
    let hello = doc_slot(Slot::Title, "Hello");
    let planned = CompiledFilterRuleSet::compile(&[bomb, sibling]).evaluate(&hello.ctx());
    assert_eq!(planned.matched_rule_ids, vec!["ok".to_string()]);
    assert_eq!(planned.star, Some(true));
    assert!(planned.mark_read.is_none());

    let negated_bomb = rule(
        "neg-bomb",
        80,
        FilterScope::All,
        FilterMatchMode::All,
        vec![cond(
            FilterField::Title,
            FilterOperator::NotMatchesRegex,
            "[",
            false,
        )],
        read_action(true),
    );
    let planned = CompiledFilterRuleSet::compile(&[negated_bomb]).evaluate(&hello.ctx());
    assert!(planned.matched_rule_ids.is_empty());
    assert!(planned.mark_read.is_none());

    let err = validate_filter_rule_input(
        "Matrix",
        &FilterScope::All,
        &[cond(
            FilterField::PlainText,
            FilterOperator::MatchesRegex,
            "a{100000}",
            true,
        )],
        &read_action(true),
    )
    .unwrap_err();
    assert_eq!(err.code(), ErrorCode::ValidationFailed);
    assert!(validate_filter_rule_input(
        "Matrix",
        &FilterScope::All,
        &[cond(
            FilterField::Title,
            FilterOperator::Contains,
            "新闻",
            false
        )],
        &read_action(true),
    )
    .is_ok());

    let mut disabled = hello_rule("off", 100, read_action(true));
    disabled.enabled = false;
    let mut invalid = hello_rule("bad", 90, read_action(false));
    invalid.validation_state = RuleValidationState::Invalid;
    let live = hello_rule("live", 1, actions(None, Some(true), None, None));
    let planned = CompiledFilterRuleSet::compile(&[disabled, invalid, live]).evaluate(&hello.ctx());
    assert_eq!(planned.matched_rule_ids, vec!["live".to_string()]);
    assert_eq!(planned.star, Some(true));
    assert!(planned.mark_read.is_none());
}

fn capture_rule(item_selector: &str) -> SiteCaptureRule {
    SiteCaptureRule {
        list_url: "https://example.com/list".into(),
        item_selector: item_selector.into(),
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

fn expect_validation(rule: &SiteCaptureRule, message: &str) {
    let err = validate_capture_rule(rule).expect_err("expected validation error");
    assert_eq!(err.code(), ErrorCode::ValidationFailed);
    assert_eq!(err.to_string(), message);
}

fn expect_invalid_selector(rule: &SiteCaptureRule) {
    let err = validate_capture_rule(rule).expect_err("expected invalid selector");
    assert_eq!(err.code(), ErrorCode::ValidationFailed);
    assert!(
        err.to_string().starts_with("CSS selector is invalid:"),
        "{err}"
    );
}

fn run_capture(
    html: &str,
    page_url: &str,
    rule: &SiteCaptureRule,
    source_id: &str,
    fetched_at: i64,
) -> CaptureExecutionOutput {
    let url = Url::parse(page_url).expect("page url");
    let output = execute_capture_rule(html, &url, rule, source_id, fetched_at).expect("capture");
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
    output
}

const HOST_CASES: &[HostCase] = &[
    HostCase {
        url: "https://news.ycombinator.com/",
        ids: &["hackernews"],
    },
    HostCase {
        url: "https://news.ycombinator.com/newest",
        ids: &["hackernews"],
    },
    HostCase {
        url: "https://NEWS.YCOMBINATOR.COM/item?id=1",
        ids: &["hackernews"],
    },
    HostCase {
        url: "https://foo.news.ycombinator.com/",
        ids: &["hackernews"],
    },
    HostCase {
        url: "https://www.news.ycombinator.com/",
        ids: &["hackernews"],
    },
    HostCase {
        url: "https://news.ycombinator.com:443/",
        ids: &["hackernews"],
    },
    HostCase {
        url: "https://user:pass@news.ycombinator.com/x",
        ids: &["hackernews"],
    },
    HostCase {
        url: "https://lobste.rs/",
        ids: &["lobsters"],
    },
    HostCase {
        url: "https://Lobste.RS/newest",
        ids: &["lobsters"],
    },
    HostCase {
        url: "https://old.lobste.rs/",
        ids: &["lobsters"],
    },
    HostCase {
        url: "https://lobste.rs:8443/s/1",
        ids: &["lobsters"],
    },
    HostCase {
        url: "https://github.com/trending",
        ids: &["github-trending"],
    },
    HostCase {
        url: "https://www.github.com/",
        ids: &["github-trending"],
    },
    HostCase {
        url: "https://gist.github.com/foo",
        ids: &["github-trending"],
    },
    HostCase {
        url: "https://arxiv.org/list/cs/recent",
        ids: &["arxiv-recent"],
    },
    HostCase {
        url: "https://export.arxiv.org/list/cs/recent",
        ids: &["arxiv-recent"],
    },
    HostCase {
        url: "https://old.reddit.com/",
        ids: &[],
    },
    HostCase {
        url: "https://old.reddit.com/r/rust",
        ids: &[],
    },
    HostCase {
        url: "https://www.reddit.com/",
        ids: &[],
    },
    HostCase {
        url: "https://np.reddit.com/",
        ids: &[],
    },
    HostCase {
        url: "https://evil-ycombinator.com/",
        ids: &[],
    },
    HostCase {
        url: "https://notnews.ycombinator.com/",
        ids: &[],
    },
    HostCase {
        url: "https://news.ycombinator.com.evil.com/",
        ids: &[],
    },
    HostCase {
        url: "https://evil-lobste.rs/",
        ids: &[],
    },
    HostCase {
        url: "https://notlobste.rs/",
        ids: &[],
    },
    HostCase {
        url: "https://lobste.rs.evil.org/",
        ids: &[],
    },
    HostCase {
        url: "https://notgithub.com/",
        ids: &[],
    },
    HostCase {
        url: "https://github.com.evil.com/",
        ids: &[],
    },
    HostCase {
        url: "https://pages.github.io/",
        ids: &[],
    },
    HostCase {
        url: "https://arxiv.org.attacker.com/",
        ids: &[],
    },
    HostCase {
        url: "https://example.com/",
        ids: &[],
    },
    HostCase {
        url: "https://photos.example.com/a",
        ids: &[],
    },
];

#[test]
fn m2_capture_catalog_validate_and_host_matrix() {
    let catalog = list_site_catalog();
    assert!(catalog.len() >= 6);
    for entry in &catalog {
        validate_capture_rule(&entry.default_rule)
            .unwrap_or_else(|err| panic!("{} failed validation: {err}", entry.id));
        assert!(!entry.id.is_empty());
        assert!(!entry.name.is_empty());
        assert!(!entry.default_rule.item_selector.is_empty());
    }
    for required in [
        "hackernews",
        "lobsters",
        "github-trending",
        "arxiv-recent",
        "generic-photo-gallery",
        "generic-forum-thread",
    ] {
        assert!(
            catalog.iter().any(|entry| entry.id == required),
            "{required}"
        );
    }
    assert!(
        catalog
            .iter()
            .filter(|entry| entry.domain_pattern == "*")
            .count()
            >= 2
    );

    for case in HOST_CASES {
        let parsed = Url::parse(case.url).expect("host case url");
        let matched = match_site_catalog(&parsed);
        let got: Vec<&str> = matched.iter().map(|entry| entry.id.as_str()).collect();
        assert_eq!(got, case.ids, "{}", case.url);
        for entry in &matched {
            assert_ne!(entry.domain_pattern, "*");
            assert_eq!(entry.default_rule.list_url, parsed.to_string());
            let original = catalog
                .iter()
                .find(|candidate| candidate.id == entry.id)
                .expect("catalog id");
            assert_eq!(
                entry.default_rule.item_selector,
                original.default_rule.item_selector
            );
            if parsed.username().is_empty() && parsed.password().is_none() {
                assert!(
                    validate_capture_rule(&entry.default_rule).is_ok(),
                    "{}",
                    case.url
                );
            }
        }
    }
    assert!(match_site_catalog(&Url::parse("file:///tmp/x").expect("file url")).is_empty());
}

#[test]
fn m2_capture_selector_escape_and_complexity() {
    let escape = "CSS selector must not contain escapes or control characters";
    let mut rule = capture_rule(":\\68 as(img)");
    expect_validation(&rule, escape);
    rule.item_selector = "\\003a has(a)".into();
    expect_validation(&rule, escape);
    rule.item_selector = "div\u{0000}span".into();
    expect_validation(&rule, escape);
    rule.item_selector = "div\u{0007}".into();
    expect_validation(&rule, escape);
    rule.item_selector = "article".into();
    rule.content_selector = Some("section:has(img)".into());
    expect_validation(&rule, "CSS selector must not use :has()");
    rule.content_selector = None;
    rule.item_selector = "article:has(img)".into();
    expect_validation(&rule, "CSS selector must not use :has()");
    rule.item_selector = "section:HAS( img )".into();
    expect_validation(&rule, "CSS selector must not use :has()");
    rule.item_selector = ":nth-child(2n of .item)".into();
    expect_validation(&rule, "CSS selector must not use the :nth- of syntax");
    rule.item_selector = ":nth-child( 2n of .item )".into();
    expect_validation(&rule, "CSS selector must not use the :nth- of syntax");
    rule.item_selector = "li:nth-child(2)".into();
    assert!(validate_capture_rule(&rule).is_ok());
    rule.item_selector = "li:nth-of-type(2)".into();
    assert!(validate_capture_rule(&rule).is_ok());

    rule.item_selector = "a, b, c, d, e, f, g, h, i".into();
    expect_validation(&rule, "CSS selector has too many comma-separated branches");
    rule.item_selector = "a, b, c, d, e, f, g, h".into();
    assert!(validate_capture_rule(&rule).is_ok());
    rule.item_selector = "a b c d e f g h i j".into();
    expect_validation(&rule, "CSS selector has too many combinators");
    rule.item_selector = "a > b > c > d > e > f > g > h > i > j".into();
    expect_validation(&rule, "CSS selector has too many combinators");
    rule.item_selector = "a > b > c > d > e > f > g > h > i".into();
    assert!(validate_capture_rule(&rule).is_ok());
    rule.item_selector = ":is(a):not(b):where(c)".into();
    expect_validation(
        &rule,
        "CSS selector may use :is(), :not(), or :where() at most twice",
    );
    rule.item_selector = ":is(:not(:where(a)))".into();
    expect_validation(
        &rule,
        "CSS selector may use :is(), :not(), or :where() at most twice",
    );
    rule.item_selector = ":is(a):where(b)".into();
    assert!(validate_capture_rule(&rule).is_ok());
    rule.item_selector = ":not(a):not(b)".into();
    assert!(validate_capture_rule(&rule).is_ok());

    rule.item_selector = "div[class=\"item\"".into();
    expect_invalid_selector(&rule);
    rule.item_selector = "div:is(a".into();
    expect_invalid_selector(&rule);
    rule.item_selector = "a > > b".into();
    expect_invalid_selector(&rule);
    rule.item_selector = "   ".into();
    expect_validation(
        &rule,
        "Capture rule item_selector is required unless JSON-LD extraction is enabled",
    );
    rule.item_selector = "article".into();
    rule.title_selector = Some("   ".into());
    expect_validation(&rule, "CSS selector must be between 1 and 256 bytes");
    rule.title_selector = None;
    rule.item_selector = "a".repeat(257);
    expect_validation(&rule, "CSS selector must be between 1 and 256 bytes");
    rule.item_selector = "a".repeat(256);
    assert!(validate_capture_rule(&rule).is_ok());
    rule.item_selector = "a[title=\"> > > > > > > > > >\"]".into();
    assert!(validate_capture_rule(&rule).is_ok());
    rule.item_selector = "a[title=\"a, b, c, d, e, f, g, h, i, j\"]".into();
    assert!(validate_capture_rule(&rule).is_ok());

    rule.item_selector = "article".into();
    rule.image_attr = Some("href\u{0000}".into());
    expect_validation(&rule, "Attribute name contains control characters");
    rule.image_attr = Some("1href".into());
    expect_validation(
        &rule,
        "Attribute name must match ^[A-Za-z_:][A-Za-z0-9_.:-]{0,63}$",
    );
    rule.image_attr = Some(format!("a{}", "b".repeat(64)));
    expect_validation(
        &rule,
        "Attribute name must match ^[A-Za-z_:][A-Za-z0-9_.:-]{0,63}$",
    );
    rule.image_attr = Some(format!("a{}", "b".repeat(63)));
    assert!(validate_capture_rule(&rule).is_ok());
    rule.image_attr = Some("data-parent.id".into());
    assert!(validate_capture_rule(&rule).is_ok());
    rule.image_attr = None;

    rule.max_items = 0;
    expect_validation(&rule, "Capture rule max_items must be between 1 and 100");
    rule.max_items = 101;
    expect_validation(&rule, "Capture rule max_items must be between 1 and 100");
    rule.max_items = 100;
    assert!(validate_capture_rule(&rule).is_ok());
    rule.list_url = "javascript:alert(1)".into();
    expect_validation(&rule, "Feed URL must use http or https");
    rule.list_url = "https://example.com/list".into();
    rule.item_selector.clear();
    expect_validation(
        &rule,
        "Capture rule item_selector is required unless JSON-LD extraction is enabled",
    );
    rule.use_json_ld = true;
    assert!(validate_capture_rule(&rule).is_ok());

    let mut branches = capture_rule("article, .story, li, div, p, section, main, aside");
    branches.title_selector = Some("a".into());
    branches.link_selector = Some("a".into());
    branches.link_attr = Some("href".into());
    let html = "<html><body><article class=\"story\"><a href=\"https://example.com/s\">Ok</a></article></body></html>";
    let output = run_capture(
        html,
        "https://example.com/dir/page",
        &branches,
        "src_sel",
        1,
    );
    assert_eq!(output.candidates.len(), 1);
    assert_eq!(output.candidates[0].title, "Ok");

    let mut logical = capture_rule(":is(article):where(.story)");
    logical.title_selector = Some("a".into());
    logical.link_selector = Some("a".into());
    logical.link_attr = Some("href".into());
    let output = run_capture(html, "https://example.com/dir/page", &logical, "src_sel", 1);
    assert_eq!(output.candidates.len(), 1);

    let page = Url::parse("https://example.com/dir/page").unwrap();
    let err =
        execute_capture_rule(html, &page, &capture_rule("article:has(img)"), "src", 1).unwrap_err();
    assert_eq!(err.code(), ErrorCode::ValidationFailed);
    assert_eq!(err.to_string(), "CSS selector must not use :has()");
    let err = execute_capture_rule(
        html,
        &page,
        &capture_rule(":nth-child(2n of .item)"),
        "src",
        1,
    )
    .unwrap_err();
    assert_eq!(err.code(), ErrorCode::ValidationFailed);
    let err = execute_capture_rule(
        html,
        &page,
        &capture_rule("a, b, c, d, e, f, g, h, i"),
        "src",
        1,
    )
    .unwrap_err();
    assert_eq!(err.code(), ErrorCode::ValidationFailed);
}

#[test]
fn m2_capture_multimodal_edges_and_fragment_dedup() {
    let html = r#"<html><head>
<meta property="og:title" content="Gallery Page">
<base href="https://cdn.example.com/media/">
</head><body>
<article class="story" data-parent-id=" parent-9 " data-reply-to="not-parent">
<a class="story-link" href="https://example.com/story#section-1">Story Title</a>
<p class="sum">A café summary</p>
<span class="by">Ada</span>
<time datetime="2024-06-01T08:30:00Z">June 1</time>
<picture>
<source srcset="  https://cdn.example.com/pic-1x.jpg   1x, https://cdn.example.com/pic-2x.jpg 2x " type=" image/jpeg ">
<img data-src="  https://cdn.example.com/lazy.png  " alt="Lazy pic">
</picture>
<img src="https://cdn.example.com/kept.jpg" data-src="https://cdn.example.com/dropped.jpg" width="640" height="480" alt="Kept">
<img src="" data-src="https://cdn.example.com/empty-src.png">
<img src="javascript:alert(1)">
<video poster="https://cdn.example.com/poster.jpg">
<source src="https://cdn.example.com/live.m3u8" type="application/vnd.apple.mpegurl">
</video>
<audio src="https://cdn.example.com/ep.mp3" type="audio/mpeg"></audio>
<a class="stream" href="/stream.m3u8">Live</a>
</article>
<article class="story">
<a class="story-link" href="https://example.com/story#other">Dup Title</a>
<p class="sum">Duplicate</p>
</article>
<article class="story">
<a class="story-link" href="https://example.com/story?x=1#frag">Query Title</a>
<p class="sum">Query summary</p>
</article>
<article class="story">
<a class="story-link" href="https://example.com/other#frag">Other Story</a>
<p class="sum">Other summary</p>
</article>
</body></html>"#;
    let mut rule = capture_rule("article.story");
    rule.title_selector = Some("a.story-link".into());
    rule.link_selector = Some("a.story-link".into());
    rule.link_attr = Some("href".into());
    rule.summary_selector = Some("p.sum".into());
    rule.author_selector = Some(".by".into());
    rule.published_selector = Some("time".into());
    rule.published_attr = Some("datetime".into());
    rule.image_selector = Some("picture, img".into());
    rule.media_selector = Some("video, audio, a.stream".into());
    rule.thread_parent_selector = Some("[data-parent-id]".into());
    rule.thread_parent_attr = Some("data-parent-id".into());
    let output = run_capture(html, "https://example.com/dir/page", &rule, "src_mm", 77);
    assert_eq!(output.page_title.as_deref(), Some("Gallery Page"));
    let titles: Vec<&str> = output
        .candidates
        .iter()
        .map(|doc| doc.title.as_str())
        .collect();
    assert_eq!(titles, vec!["Story Title", "Query Title", "Other Story"]);
    let story = &output.candidates[0];
    assert_eq!(
        story.canonical_url.as_deref(),
        Some("https://example.com/story#section-1")
    );
    assert_eq!(
        story.id,
        deterministic_document_id("src_mm", "https://example.com/story")
    );
    assert_eq!(story.summary, "A café summary");
    assert_eq!(story.author.as_deref(), Some("Ada"));
    assert!(!story.published_at_estimated);
    assert_eq!(
        story.published_at,
        parse_flexible_timestamp_ms("2024-06-01T08:30:00Z").expect("timestamp")
    );
    let parent_id = deterministic_document_id("src_mm", "parent-9");
    let not_parent = deterministic_document_id("src_mm", "not-parent");
    assert_eq!(story.thread_parent_id.as_deref(), Some(parent_id.as_str()));
    assert_ne!(story.thread_parent_id.as_deref(), Some(not_parent.as_str()));
    let urls: Vec<&str> = story
        .attachments
        .iter()
        .map(|item| item.url.as_str())
        .collect();
    assert_eq!(
        urls,
        vec![
            "https://cdn.example.com/pic-1x.jpg",
            "https://cdn.example.com/lazy.png",
            "https://cdn.example.com/kept.jpg",
            "https://cdn.example.com/empty-src.png",
            "https://cdn.example.com/live.m3u8",
            "https://cdn.example.com/ep.mp3",
            "https://cdn.example.com/stream.m3u8",
        ]
    );
    let kinds: Vec<MediaKind> = story.attachments.iter().map(|item| item.kind).collect();
    assert_eq!(
        kinds,
        vec![
            MediaKind::Image,
            MediaKind::Image,
            MediaKind::Image,
            MediaKind::Image,
            MediaKind::HlsStream,
            MediaKind::Audio,
            MediaKind::HlsStream,
        ]
    );
    assert_eq!(
        story.attachments[0].mime_type.as_deref(),
        Some("image/jpeg")
    );
    assert_eq!(story.attachments[1].title.as_deref(), Some("Lazy pic"));
    assert_eq!(story.attachments[2].width, Some(640));
    assert_eq!(story.attachments[2].height, Some(480));
    assert_eq!(story.attachments[2].title.as_deref(), Some("Kept"));
    assert_eq!(
        story.attachments[4].mime_type.as_deref(),
        Some("application/vnd.apple.mpegurl")
    );
    assert_eq!(
        story.attachments[5].mime_type.as_deref(),
        Some("audio/mpeg")
    );
    assert!(story
        .attachments
        .iter()
        .all(|item| item.url != "https://cdn.example.com/pic-2x.jpg"));
    assert!(story
        .attachments
        .iter()
        .all(|item| item.url != "https://cdn.example.com/dropped.jpg"));
    assert!(story
        .attachments
        .iter()
        .all(|item| item.url != "https://cdn.example.com/poster.jpg"));
    assert!(story
        .attachments
        .iter()
        .all(|item| !item.url.starts_with("javascript:")));

    let query = &output.candidates[1];
    assert_eq!(query.title, "Query Title");
    assert_eq!(
        query.canonical_url.as_deref(),
        Some("https://example.com/story?x=1#frag")
    );
    assert_eq!(
        query.id,
        deterministic_document_id("src_mm", "https://example.com/story?x=1")
    );
    assert_eq!(query.summary, "Query summary");
    assert!(query.published_at_estimated);
    assert_eq!(query.published_at, 77);
    assert!(query.thread_parent_id.is_none());
    let other = &output.candidates[2];
    assert_eq!(
        other.canonical_url.as_deref(),
        Some("https://example.com/other#frag")
    );
    assert_eq!(
        other.id,
        deterministic_document_id("src_mm", "https://example.com/other")
    );
    assert_eq!(other.summary, "Other summary");

    let mut poster = capture_rule("article.story");
    poster.title_selector = Some("a.story-link".into());
    poster.link_selector = Some("a.story-link".into());
    poster.link_attr = Some("href".into());
    poster.image_selector = Some("video".into());
    poster.image_attr = Some("poster".into());
    let output = run_capture(
        html,
        "https://example.com/dir/page",
        &poster,
        "src_poster",
        77,
    );
    assert_eq!(output.candidates.len(), 3);
    let urls: Vec<&str> = output.candidates[0]
        .attachments
        .iter()
        .map(|item| item.url.as_str())
        .collect();
    assert_eq!(urls, vec!["https://cdn.example.com/poster.jpg"]);
    assert_eq!(output.candidates[0].attachments[0].kind, MediaKind::Image);
    assert!(output.candidates[1].attachments.is_empty());
    assert!(output.candidates[2].attachments.is_empty());
}

#[test]
fn m2_capture_thread_parent_attribute_priority() {
    let html = r#"<html><body>
<article class="row" data-parent-id=" pid " data-reply-to="reply">
<a class="story-link" href="https://example.com/a1">A1</a>
</article>
<article class="row" data-comment-parent="cpar">
<a class="story-link" href="https://example.com/a2">A2</a>
</article>
<article class="row" data-reply-to=" only-reply ">
<a class="story-link" href="https://example.com/a3">A3</a>
</article>
</body></html>"#;
    let mut rule = capture_rule("article.row");
    rule.title_selector = Some("a.story-link".into());
    rule.link_selector = Some("a.story-link".into());
    rule.link_attr = Some("href".into());
    rule.thread_parent_selector = Some("article.row".into());
    let output = run_capture(html, "https://example.com/thread", &rule, "src_thr", 5);
    assert_eq!(output.candidates.len(), 3);
    let pid = deterministic_document_id("src_thr", "pid");
    let reply = deterministic_document_id("src_thr", "reply");
    let cpar = deterministic_document_id("src_thr", "cpar");
    let only_reply = deterministic_document_id("src_thr", "only-reply");
    assert_eq!(
        output.candidates[0].thread_parent_id.as_deref(),
        Some(pid.as_str())
    );
    assert_ne!(
        output.candidates[0].thread_parent_id.as_deref(),
        Some(reply.as_str())
    );
    assert_eq!(
        output.candidates[1].thread_parent_id.as_deref(),
        Some(cpar.as_str())
    );
    assert_eq!(
        output.candidates[2].thread_parent_id.as_deref(),
        Some(only_reply.as_str())
    );
}

fn accounted_bytes(doc: &CandidateFeedDocument) -> usize {
    let mut total = doc.id.len()
        + doc.title.len()
        + doc.summary.len()
        + doc.content_html.len()
        + doc.plain_text.len()
        + doc.feed_content_hash.len();
    if let Some(url) = &doc.canonical_url {
        total = total.saturating_add(url.len());
    }
    if let Some(author) = &doc.author {
        total = total.saturating_add(author.len());
    }
    if let Some(parent) = &doc.thread_parent_id {
        total = total.saturating_add(parent.len());
    }
    for attachment in &doc.attachments {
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

#[test]
fn m2_capture_utf8_field_and_total_caps() {
    let title = format!("{}{CRAB}{EXT_B}", "测".repeat(511));
    let author = format!("{}{CRAB}{EXT_B}", "a".repeat(255));
    let summary_cut = format!("{}{CRAB}ZQ", "s".repeat(4094));
    let summary_fit = format!("{}{CRAB}ZQ", "s".repeat(4092));
    let prefix = format!("HEAD{}", "c".repeat(131_069 - 4));
    assert_eq!(prefix.len(), 131_069);
    let body = format!("{prefix}{EXT_B}TAIL");
    let html = format!(
        "<html><body>\
<article>\
<a href=\"https://example.com/cap-cut\">{title}</a>\
<span class=\"author\">{author}</span>\
<p>{summary_cut}</p>\
<div class=\"body\">{body}</div>\
</article>\
<article>\
<a href=\"https://example.com/cap-fit\">Fit</a>\
<p>{summary_fit}</p>\
</article>\
</body></html>"
    );
    let mut rule = capture_rule("article");
    rule.title_selector = Some("a".into());
    rule.link_selector = Some("a".into());
    rule.link_attr = Some("href".into());
    rule.author_selector = Some(".author".into());
    rule.summary_selector = Some("p".into());
    rule.content_selector = Some(".body".into());
    let output = run_capture(&html, "https://example.com/caps", &rule, "src_cap", 3);
    assert_eq!(output.candidates.len(), 2);
    let cut = &output.candidates[0];
    assert_eq!(cut.title.chars().count(), TITLE_CHARS);
    assert!(cut.title.ends_with(CRAB));
    assert!(!cut.title.contains(EXT_B));
    let author = cut.author.as_deref().expect("author");
    assert_eq!(author.chars().count(), AUTHOR_CHARS);
    assert!(author.ends_with(CRAB));
    assert!(!author.contains(EXT_B));
    assert_eq!(cut.summary.len(), 4094);
    assert!(cut.summary.chars().all(|ch| ch == 's'));
    assert!(!cut.summary.contains(CRAB));
    assert!(!cut.summary.contains('Z'));
    assert!(cut.plain_text.contains("HEAD"));
    assert!(!cut.plain_text.contains(EXT_B));
    assert!(!cut.plain_text.contains("TAIL"));
    assert!(cut.plain_text.len() <= CONTENT_BYTES);
    assert!(cut.content_html.len() <= CONTENT_BYTES);
    assert!(cut.summary.len() <= SUMMARY_BYTES);

    let fit = &output.candidates[1];
    assert_eq!(fit.summary.len(), SUMMARY_BYTES);
    assert!(fit.summary.ends_with(CRAB));
    assert!(!fit.summary.contains('Z'));

    let blob = format!("{CRAB}{}", "y".repeat(180_000));
    let mut heavy = String::from("<html><body>");
    for index in 0..20 {
        heavy.push_str(&format!(
            "<article><a href=\"https://example.com/h{index}\">H{index}</a>\
<div class=\"body\">{blob}</div></article>"
        ));
    }
    heavy.push_str("</body></html>");
    rule.max_items = 100;
    rule.author_selector = None;
    rule.summary_selector = None;
    let output = run_capture(&heavy, "https://example.com/caps", &rule, "src_cap", 3);
    assert!(!output.candidates.is_empty());
    assert!(output.candidates.len() < 20);
    let mut sum = 0usize;
    for doc in &output.candidates {
        assert!(doc.title.chars().count() <= TITLE_CHARS);
        assert!(doc.summary.len() <= SUMMARY_BYTES);
        assert!(doc.content_html.len() <= CONTENT_BYTES);
        assert!(doc.plain_text.len() <= CONTENT_BYTES);
        sum = sum.saturating_add(accounted_bytes(doc));
    }
    assert!(sum <= MAX_CAPTURE_TOTAL_BYTES);
    assert!(output.candidates[0].plain_text.contains(CRAB));
}

fn article_json(headline: &str, url: &str) -> String {
    format!(r#"{{"@type":"NewsArticle","headline":"{headline}","url":"{url}"}}"#)
}

fn wrap_graph(levels: usize, inner: &str) -> String {
    let mut json = inner.to_string();
    for _ in 0..levels {
        json = format!(r#"{{"@graph":[{json}]}}"#);
    }
    json
}

fn ld_script(ty: &str, json: &str) -> String {
    format!(r#"<script type="{ty}">{json}</script>"#)
}

fn page_with_scripts(scripts: &[String]) -> String {
    let mut html = String::from("<html><head>");
    for script in scripts {
        html.push_str(script);
    }
    html.push_str("</head><body></body></html>");
    html
}

fn json_rule() -> SiteCaptureRule {
    let mut rule = capture_rule("");
    rule.use_json_ld = true;
    rule.max_items = 30;
    rule.list_url = "https://example.com/json".into();
    rule
}

#[test]
fn m2_capture_json_ld_malformed_nested_and_block_cap() {
    let root = r#"{"@type":"NewsArticle","headline":"RootArticle","url":"https://example.com/root","datePublished":"2024-06-01T08:30:00Z","author":{"@type":"Person","name":"Ada Lovelace"},"image":"https://cdn.example.com/root.jpg"}"#;
    let shallow = r#"{"@type":"BlogPosting","headline":"Shallow","url":"https://example.com/shallow","author":["Ada","Grace"]}"#;
    let array = r#"["nope",{"@type":"Person","name":"SkipPerson"},{"@type":"BlogPosting","headline":"FromArray","url":"https://example.com/from-array"}]"#;
    let item_list = r#"{"@type":"ItemList","itemListElement":[{"@type":"ListItem","item":{"@type":"NewsArticle","headline":"Listed","url":"https://example.com/listed"}}]}"#;
    let buried = wrap_graph(12, &article_json("Buried", "https://example.com/buried"));
    let main = article_json("MainStay", "https://example.com/main");
    let buried_and_main = format!(r#"{{"@graph":[{buried}],"mainEntity":{main}}}"#);
    let graph_object = r#"{"@graph":{"@type":"NewsArticle","headline":"GraphObject","url":"https://example.com/graph-object#section"}}"#;
    let type_array = r#"{"@type":["CreativeWork","NewsArticle"],"headline":"TypeArray","url":"https://example.com/type-array"}"#;
    let scripts = vec![
        ld_script(
            "application/ld+json",
            r#"{"@type":"NewsArticle","headline":"新闻截断""#,
        ),
        ld_script("application/ld+json", root),
        ld_script(
            "application/ld+json",
            &wrap_graph(
                4,
                &article_json("DepthKept", "https://example.com/depth-kept"),
            ),
        ),
        ld_script(
            "application/ld+json",
            &wrap_graph(
                5,
                &article_json("DepthDropped", "https://example.com/depth-dropped"),
            ),
        ),
        ld_script("application/ld+json", "not-json"),
        ld_script("application/ld+json", shallow),
        ld_script(
            "text/javascript",
            &article_json("FromJs", "https://example.com/js"),
        ),
        ld_script(
            "application/ld+json; charset=utf-8",
            &article_json("CharsetOne", "https://example.com/charset"),
        ),
        ld_script(
            " application/ld+json ",
            &article_json("TrimmedType", "https://example.com/trimmed"),
        ),
        ld_script("application/ld+json", array),
        ld_script("application/ld+json", item_list),
        ld_script("application/ld+json", "not-json"),
        ld_script("application/ld+json", &buried_and_main),
        ld_script(
            "application/ld+json",
            &wrap_graph(
                30,
                &article_json("WayTooDeep", "https://example.com/way-deep"),
            ),
        ),
        ld_script("application/ld+json", type_array),
        ld_script(
            "application/ld+json+extra",
            &article_json("FromBadType", "https://example.com/bad-type"),
        ),
        ld_script("application/ld+json", graph_object),
    ];
    let output = run_capture(
        &page_with_scripts(&scripts),
        "https://example.com/json",
        &json_rule(),
        "src_json",
        4242,
    );
    let titles: Vec<&str> = output
        .candidates
        .iter()
        .map(|doc| doc.title.as_str())
        .collect();
    assert_eq!(
        titles,
        vec![
            "RootArticle",
            "DepthKept",
            "Shallow",
            "CharsetOne",
            "TrimmedType",
            "FromArray",
            "Listed",
            "MainStay",
            "TypeArray",
            "GraphObject",
        ]
    );
    let root_doc = &output.candidates[0];
    assert_eq!(root_doc.author.as_deref(), Some("Ada Lovelace"));
    assert!(!root_doc.published_at_estimated);
    assert_eq!(
        root_doc.published_at,
        parse_flexible_timestamp_ms("2024-06-01T08:30:00Z").expect("root time")
    );
    assert!(root_doc.attachments.iter().any(|item| {
        item.url == "https://cdn.example.com/root.jpg" && item.kind == MediaKind::Image
    }));
    let shallow_doc = output
        .candidates
        .iter()
        .find(|doc| doc.title == "Shallow")
        .expect("shallow");
    assert_eq!(shallow_doc.author.as_deref(), Some("Ada, Grace"));
    assert!(shallow_doc.published_at_estimated);
    assert_eq!(shallow_doc.published_at, 4242);
    let graph = output
        .candidates
        .iter()
        .find(|doc| doc.title == "GraphObject")
        .expect("graph object");
    assert_eq!(
        graph.canonical_url.as_deref(),
        Some("https://example.com/graph-object#section")
    );
    assert_eq!(
        graph.id,
        deterministic_document_id("src_json", "https://example.com/graph-object")
    );

    let mut capped = String::from("<html><head>");
    for index in 0..17 {
        capped.push_str(&ld_script(
            "application/ld+json",
            &article_json(
                &format!("N{index}"),
                &format!("https://example.com/n{index}"),
            ),
        ));
    }
    capped.push_str("</head><body></body></html>");
    let output = run_capture(
        &capped,
        "https://example.com/json",
        &json_rule(),
        "src_json",
        1,
    );
    assert_eq!(output.candidates.len(), 16);
    assert_eq!(output.candidates[0].title, "N0");
    assert_eq!(output.candidates[15].title, "N15");
    assert!(output.candidates.iter().all(|doc| doc.title != "N16"));

    let mut blocked = String::from("<html><head>");
    for _ in 0..16 {
        blocked.push_str(&ld_script("application/ld+json", "not-json"));
    }
    blocked.push_str(&ld_script(
        "application/ld+json",
        &article_json("OnlyAfterCap", "https://example.com/after-cap"),
    ));
    blocked.push_str("</head><body></body></html>");
    let output = run_capture(
        &blocked,
        "https://example.com/json",
        &json_rule(),
        "src_json",
        1,
    );
    assert!(output.candidates.is_empty());

    let mut kept = String::from("<html><head>");
    for _ in 0..15 {
        kept.push_str(&ld_script("application/ld+json", "{"));
    }
    kept.push_str(&ld_script(
        "application/ld+json",
        &article_json("KeptAfterInvalid", "https://example.com/kept-after"),
    ));
    kept.push_str("</head><body></body></html>");
    let output = run_capture(
        &kept,
        "https://example.com/json",
        &json_rule(),
        "src_json",
        1,
    );
    assert_eq!(output.candidates.len(), 1);
    assert_eq!(output.candidates[0].title, "KeptAfterInvalid");
}
