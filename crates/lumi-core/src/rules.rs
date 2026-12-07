//! ReDoS-resistant filter-rule validation and evaluation.
//!
//! Patterns are length-capped and compiled once with a bounded Thompson NFA,
//! lazy-DFA cache, and parse-nesting limit. Haystacks are truncated on a UTF-8
//! boundary before any match runs.

use regex::{Regex, RegexBuilder};
use url::Url;

use crate::error::{ErrorCode, LumiError, LumiResult};
use crate::models::{
    DomainCommand, FilterCondition, FilterField, FilterMatchMode, FilterOperator, FilterRule,
    FilterRuleActions, FilterScope, RuleValidationState, ViewMode,
};

pub const MAX_REGEX_PATTERN_BYTES: usize = 512;
pub const MAX_CONDITIONS_PER_RULE: usize = 16;
pub const MAX_RULES_PER_USER: usize = 128;
pub const MAX_SCOPE_SOURCES: usize = 256;
pub const MAX_EVAL_TEXT_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone)]
pub struct RuleEvalContext<'a> {
    pub document_id: &'a str,
    pub source_id: Option<&'a str>,
    pub folder: Option<&'a str>,
    pub canonical_url: Option<&'a str>,
    pub title: &'a str,
    pub summary: &'a str,
    pub plain_text: &'a str,
    pub author: Option<&'a str>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlannedRuleActions {
    pub matched_rule_ids: Vec<String>,
    pub mark_read: Option<bool>,
    pub star: Option<bool>,
    pub read_later: Option<bool>,
    pub override_view_mode: Option<ViewMode>,
    pub winning_state_rule_id: Option<String>,
    pub winning_view_rule_id: Option<String>,
}

/// Compile `pattern` with hard resource caps.
///
/// `a{100000}` is rejected: counted repetitions expand while the Thompson NFA
/// is built, and the 64 KiB size cap fails that expansion instead of letting
/// it become a compile bomb.
pub fn build_safe_regex(pattern: &str, case_sensitive: bool) -> LumiResult<Regex> {
    if pattern.is_empty() || pattern.len() > MAX_REGEX_PATTERN_BYTES {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Regex pattern must be 1..=512 bytes",
        ));
    }
    RegexBuilder::new(pattern)
        .case_insensitive(!case_sensitive)
        .size_limit(64 * 1024)
        .dfa_size_limit(1024 * 1024)
        .nest_limit(32)
        .build()
        .map_err(|err| {
            LumiError::new(
                ErrorCode::ValidationFailed,
                format!("Invalid or oversized regex: {err}"),
            )
        })
}

pub fn validate_filter_rule_input(
    name: &str,
    scope: &FilterScope,
    conditions: &[FilterCondition],
    actions: &FilterRuleActions,
) -> LumiResult<()> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 128 {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Rule name must be 1..=128 characters",
        ));
    }
    if conditions.is_empty() || conditions.len() > MAX_CONDITIONS_PER_RULE {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            format!("Filter rule requires between 1 and {MAX_CONDITIONS_PER_RULE} conditions"),
        ));
    }
    for cond in conditions {
        let value = cond.value.trim();
        if value.is_empty() || value.len() > 512 {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                "Condition value must be 1..=512 bytes",
            ));
        }
    }
    match scope {
        FilterScope::All => {}
        FilterScope::Folder { folder } => {
            if folder.trim().is_empty() {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "Folder scope must be non-empty",
                ));
            }
        }
        FilterScope::Sources { source_ids } => {
            if source_ids.is_empty() || source_ids.len() > MAX_SCOPE_SOURCES {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    format!("Source scope requires between 1 and {MAX_SCOPE_SOURCES} sources"),
                ));
            }
        }
    }
    if !actions.has_any_action() {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Filter rule requires at least one action",
        ));
    }
    for cond in conditions {
        if is_regex_operator(cond.operator) {
            build_safe_regex(&cond.value, cond.case_sensitive)?;
        }
    }
    Ok(())
}

#[derive(Debug, Clone)]
struct CompiledCondition {
    field: FilterField,
    operator: FilterOperator,
    value: String,
    case_sensitive: bool,
    regex: Option<Regex>,
}

#[derive(Debug, Clone)]
struct CompiledRule {
    id: String,
    scope: FilterScope,
    match_mode: FilterMatchMode,
    conditions: Vec<CompiledCondition>,
    actions: FilterRuleActions,
}

#[derive(Debug, Clone)]
pub struct CompiledFilterRuleSet {
    rules: Vec<CompiledRule>,
}

impl CompiledFilterRuleSet {
    /// Keep enabled, valid rules, highest priority first (`id` ascending on ties).
    ///
    /// At most [`MAX_RULES_PER_USER`] rules are kept. A rule whose regex fails
    /// to compile is skipped; compilation never panics.
    pub fn compile(rules: &[FilterRule]) -> Self {
        let mut selected: Vec<&FilterRule> = rules
            .iter()
            .filter(|rule| rule.enabled && rule.validation_state == RuleValidationState::Valid)
            .collect();
        selected.sort_by(|left, right| {
            right
                .priority
                .cmp(&left.priority)
                .then_with(|| left.id.cmp(&right.id))
        });
        if selected.len() > MAX_RULES_PER_USER {
            selected.truncate(MAX_RULES_PER_USER);
        }
        let compiled = selected
            .iter()
            .filter_map(|rule| compile_rule(rule))
            .collect();
        Self { rules: compiled }
    }

    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    pub fn evaluate(&self, ctx: &RuleEvalContext<'_>) -> PlannedRuleActions {
        if self.rules.is_empty() {
            return PlannedRuleActions::default();
        }
        let texts = PreparedText::from_context(ctx);
        let mut planned = PlannedRuleActions::default();
        for rule in &self.rules {
            if !rule_matches(rule, ctx, &texts) {
                continue;
            }
            planned.matched_rule_ids.push(rule.id.clone());
            apply_actions(&mut planned, rule);
        }
        planned
    }
}

/// Commands for a freshly ingested, still-unread document.
///
/// `mark_read: Some(false)` is dropped: the document is already unread, so only
/// an explicit mark-read changes state. Star, read-later, and view overrides
/// are emitted whenever a matching rule sets them.
pub fn plan_ingest_rule_commands(
    compiled: &CompiledFilterRuleSet,
    ctx: &RuleEvalContext<'_>,
) -> Vec<DomainCommand> {
    let planned = compiled.evaluate(ctx);
    let mut commands = Vec::new();
    let eff_mark_read = planned.mark_read.filter(|mark| *mark);
    if eff_mark_read.is_some() || planned.star.is_some() || planned.read_later.is_some() {
        commands.push(DomainCommand::SetDocumentState {
            document_id: ctx.document_id.to_string(),
            is_read: eff_mark_read,
            is_starred: planned.star,
            read_later: planned.read_later,
            progress_observed_at: None,
            cursor: None,
            rule_id: planned.winning_state_rule_id,
        });
    }
    if planned.override_view_mode.is_some() {
        commands.push(DomainCommand::SetDocumentViewMode {
            document_id: ctx.document_id.to_string(),
            view_mode_override: planned.override_view_mode,
            rule_id: planned.winning_view_rule_id,
        });
    }
    commands
}

/// Commands that change only the fields whose planned value differs from current state.
pub fn plan_manual_rule_commands(
    compiled: &CompiledFilterRuleSet,
    ctx: &RuleEvalContext<'_>,
    current_is_read: bool,
    current_is_starred: bool,
    current_has_read_later: bool,
    current_view_override: Option<ViewMode>,
) -> Vec<DomainCommand> {
    let planned = compiled.evaluate(ctx);
    let mut commands = Vec::new();
    let is_read = planned.mark_read.filter(|value| *value != current_is_read);
    let is_starred = planned.star.filter(|value| *value != current_is_starred);
    let read_later = planned
        .read_later
        .filter(|value| *value != current_has_read_later);
    if is_read.is_some() || is_starred.is_some() || read_later.is_some() {
        commands.push(DomainCommand::SetDocumentState {
            document_id: ctx.document_id.to_string(),
            is_read,
            is_starred,
            read_later,
            progress_observed_at: None,
            cursor: None,
            rule_id: planned.winning_state_rule_id.clone(),
        });
    }
    if let Some(mode) = planned.override_view_mode {
        if current_view_override != Some(mode) {
            commands.push(DomainCommand::SetDocumentViewMode {
                document_id: ctx.document_id.to_string(),
                view_mode_override: Some(mode),
                rule_id: planned.winning_view_rule_id,
            });
        }
    }
    commands
}

fn is_regex_operator(operator: FilterOperator) -> bool {
    matches!(
        operator,
        FilterOperator::MatchesRegex | FilterOperator::NotMatchesRegex
    )
}

fn compile_rule(rule: &FilterRule) -> Option<CompiledRule> {
    let mut conditions = Vec::with_capacity(rule.conditions.len());
    for cond in &rule.conditions {
        let regex = if is_regex_operator(cond.operator) {
            Some(build_safe_regex(&cond.value, cond.case_sensitive).ok()?)
        } else {
            None
        };
        conditions.push(CompiledCondition {
            field: cond.field,
            operator: cond.operator,
            value: cond.value.clone(),
            case_sensitive: cond.case_sensitive,
            regex,
        });
    }
    Some(CompiledRule {
        id: rule.id.clone(),
        scope: rule.scope.clone(),
        match_mode: rule.match_mode,
        conditions,
        actions: rule.actions.clone(),
    })
}

/// First matching rule to supply a still-unset field wins that field.
/// Later rules may fill fields the winner left unset. `winning_*_rule_id`
/// records the highest-priority rule that actually contributed that group.
fn apply_actions(planned: &mut PlannedRuleActions, rule: &CompiledRule) {
    let mut took_state = false;
    if planned.mark_read.is_none() {
        if let Some(value) = rule.actions.mark_read {
            planned.mark_read = Some(value);
            took_state = true;
        }
    }
    if planned.star.is_none() {
        if let Some(value) = rule.actions.star {
            planned.star = Some(value);
            took_state = true;
        }
    }
    if planned.read_later.is_none() {
        if let Some(value) = rule.actions.read_later {
            planned.read_later = Some(value);
            took_state = true;
        }
    }
    if took_state && planned.winning_state_rule_id.is_none() {
        planned.winning_state_rule_id = Some(rule.id.clone());
    }
    if planned.override_view_mode.is_none() {
        if let Some(mode) = rule.actions.override_view_mode {
            planned.override_view_mode = Some(mode);
            if planned.winning_view_rule_id.is_none() {
                planned.winning_view_rule_id = Some(rule.id.clone());
            }
        }
    }
}

fn rule_matches(rule: &CompiledRule, ctx: &RuleEvalContext<'_>, texts: &PreparedText<'_>) -> bool {
    if !scope_matches(&rule.scope, ctx) || rule.conditions.is_empty() {
        return false;
    }
    match rule.match_mode {
        FilterMatchMode::All => rule
            .conditions
            .iter()
            .all(|cond| condition_matches(cond, texts)),
        FilterMatchMode::Any => rule
            .conditions
            .iter()
            .any(|cond| condition_matches(cond, texts)),
    }
}

fn scope_matches(scope: &FilterScope, ctx: &RuleEvalContext<'_>) -> bool {
    match scope {
        FilterScope::All => true,
        FilterScope::Folder { folder } => {
            !folder.trim().is_empty() && ctx.folder == Some(folder.as_str())
        }
        FilterScope::Sources { source_ids } => ctx
            .source_id
            .is_some_and(|source_id| source_ids.iter().any(|id| id == source_id)),
    }
}

struct PreparedText<'a> {
    title: &'a str,
    title_lower: String,
    summary: &'a str,
    summary_lower: String,
    plain_text: &'a str,
    plain_lower: String,
    author: &'a str,
    author_lower: String,
    url: &'a str,
    url_lower: String,
}

impl<'a> PreparedText<'a> {
    fn from_context(ctx: &'a RuleEvalContext<'a>) -> Self {
        let title = truncate_utf8(ctx.title, MAX_EVAL_TEXT_BYTES);
        let summary = truncate_utf8(ctx.summary, MAX_EVAL_TEXT_BYTES);
        let plain_text = truncate_utf8(ctx.plain_text, MAX_EVAL_TEXT_BYTES);
        let author = truncate_utf8(ctx.author.unwrap_or(""), MAX_EVAL_TEXT_BYTES);
        let url = truncate_utf8(ctx.canonical_url.unwrap_or(""), MAX_EVAL_TEXT_BYTES);
        Self {
            title,
            title_lower: title.to_lowercase(),
            summary,
            summary_lower: summary.to_lowercase(),
            plain_text,
            plain_lower: plain_text.to_lowercase(),
            author,
            author_lower: author.to_lowercase(),
            url,
            url_lower: url.to_lowercase(),
        }
    }
}

fn condition_matches(cond: &CompiledCondition, texts: &PreparedText<'_>) -> bool {
    if cond.value.trim().is_empty() {
        return false;
    }
    match cond.operator {
        FilterOperator::Contains => any_field(cond.field, texts, |raw, lower| {
            text_contains(raw, lower, &cond.value, cond.case_sensitive)
        }),
        FilterOperator::NotContains => !any_field(cond.field, texts, |raw, lower| {
            text_contains(raw, lower, &cond.value, cond.case_sensitive)
        }),
        FilterOperator::Equals => any_field(cond.field, texts, |raw, lower| {
            text_equals(raw, lower, &cond.value, cond.case_sensitive)
        }),
        FilterOperator::DomainIs => any_field(cond.field, texts, |raw, _| {
            host_matches_domain(raw, &cond.value)
        }),
        FilterOperator::MatchesRegex => match &cond.regex {
            Some(regex) => any_field(cond.field, texts, |raw, _| regex.is_match(raw)),
            None => false,
        },
        FilterOperator::NotMatchesRegex => match &cond.regex {
            Some(regex) => !any_field(cond.field, texts, |raw, _| regex.is_match(raw)),
            None => false,
        },
    }
}

fn any_field(
    field: FilterField,
    texts: &PreparedText<'_>,
    mut pred: impl FnMut(&str, &str) -> bool,
) -> bool {
    match field {
        FilterField::Title => pred(texts.title, &texts.title_lower),
        FilterField::Summary => pred(texts.summary, &texts.summary_lower),
        FilterField::PlainText => pred(texts.plain_text, &texts.plain_lower),
        FilterField::Author => pred(texts.author, &texts.author_lower),
        FilterField::Url => pred(texts.url, &texts.url_lower),
        FilterField::AnyText => {
            pred(texts.title, &texts.title_lower)
                || pred(texts.summary, &texts.summary_lower)
                || pred(texts.plain_text, &texts.plain_lower)
                || pred(texts.author, &texts.author_lower)
                || pred(texts.url, &texts.url_lower)
        }
    }
}

fn text_contains(raw: &str, lower: &str, needle: &str, case_sensitive: bool) -> bool {
    if case_sensitive {
        raw.contains(needle)
    } else {
        lower.contains(&needle.to_lowercase())
    }
}

fn text_equals(raw: &str, lower: &str, needle: &str, case_sensitive: bool) -> bool {
    if case_sensitive {
        raw == needle
    } else {
        lower == needle.to_lowercase()
    }
}

/// Exact host, or a subdomain separated by a dot.
///
/// `sub.example.com` matches `example.com`. `evil-example.com` does not:
/// the character before `example.com` is `-`, not `.`.
fn host_matches_domain(raw_url: &str, target: &str) -> bool {
    let target_domain = normalize_domain(target);
    if target_domain.is_empty() {
        return false;
    }
    let Ok(parsed) = Url::parse(raw_url) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host = normalize_domain(host);
    if host.is_empty() {
        return false;
    }
    host == target_domain
        || host
            .strip_suffix(&target_domain)
            .is_some_and(|prefix| prefix.ends_with('.'))
}

fn normalize_domain(value: &str) -> String {
    value.trim().trim_end_matches('.').to_lowercase()
}

/// Cut `text` to at most `max_bytes`, backing up to a UTF-8 boundary.
///
/// Rust 2021 does not assume `str::floor_char_boundary`, so this walks at most
/// three bytes (the longest UTF-8 tail) instead of slicing mid-codepoint.
fn truncate_utf8(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn actions_read(mark_read: Option<bool>) -> FilterRuleActions {
        FilterRuleActions {
            mark_read,
            ..FilterRuleActions::default()
        }
    }

    fn cond(field: FilterField, operator: FilterOperator, value: &str) -> FilterCondition {
        FilterCondition {
            field,
            operator,
            value: value.to_string(),
            case_sensitive: false,
        }
    }

    fn cond_cs(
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

    fn context<'a>() -> RuleEvalContext<'a> {
        RuleEvalContext {
            document_id: "doc-1",
            source_id: Some("src-1"),
            folder: Some("News"),
            canonical_url: Some("https://news.example.com/story"),
            title: "Hello",
            summary: "A summary",
            plain_text: "Body text",
            author: Some("Ada"),
        }
    }

    fn valid_actions() -> FilterRuleActions {
        actions_read(Some(true))
    }

    fn assert_validation_err(
        name: &str,
        scope: &FilterScope,
        conditions: &[FilterCondition],
        actions: &FilterRuleActions,
    ) {
        let err = validate_filter_rule_input(name, scope, conditions, actions).unwrap_err();
        assert_eq!(err.code(), ErrorCode::ValidationFailed);
    }

    #[test]
    fn limits_match_contract() {
        assert_eq!(MAX_REGEX_PATTERN_BYTES, 512);
        assert_eq!(MAX_CONDITIONS_PER_RULE, 16);
        assert_eq!(MAX_RULES_PER_USER, 128);
        assert_eq!(MAX_SCOPE_SOURCES, 256);
        assert_eq!(MAX_EVAL_TEXT_BYTES, 64 * 1024);
    }

    #[test]
    fn rejects_empty_oversized_and_invalid_patterns() {
        assert_eq!(
            build_safe_regex("", true).unwrap_err().code(),
            ErrorCode::ValidationFailed
        );
        let oversized = "a".repeat(MAX_REGEX_PATTERN_BYTES + 1);
        assert_eq!(
            build_safe_regex(&oversized, false).unwrap_err().code(),
            ErrorCode::ValidationFailed
        );
        assert!(build_safe_regex(&"a".repeat(MAX_REGEX_PATTERN_BYTES), true).is_ok());
        assert_eq!(
            build_safe_regex("[", true).unwrap_err().code(),
            ErrorCode::ValidationFailed
        );
    }

    #[test]
    fn rejects_counted_repetition_compile_bomb() {
        let pattern = "a{100000}";
        assert!(pattern.len() <= MAX_REGEX_PATTERN_BYTES);
        let err = build_safe_regex(pattern, true).unwrap_err();
        assert_eq!(err.code(), ErrorCode::ValidationFailed);

        let actions = valid_actions();
        assert_validation_err(
            "Regex bomb",
            &FilterScope::All,
            &[cond(
                FilterField::Title,
                FilterOperator::MatchesRegex,
                pattern,
            )],
            &actions,
        );
    }

    #[test]
    fn regex_case_flag_and_cjk_literal() {
        let folded = build_safe_regex("Foo", false).unwrap();
        assert!(folded.is_match("foo"));
        let exact = build_safe_regex("Foo", true).unwrap();
        assert!(!exact.is_match("foo"));
        assert!(exact.is_match("Foo"));
        let cjk = build_safe_regex("新闻", true).unwrap();
        assert!(cjk.is_match("今日新闻摘要"));
        assert!(!cjk.is_match("今日摘要"));
    }

    #[test]
    fn validates_name_conditions_scope_actions_and_regex() {
        let ok = cond(FilterField::Title, FilterOperator::Contains, "news");
        let actions = valid_actions();
        assert!(validate_filter_rule_input(
            "  Inbox  ",
            &FilterScope::All,
            std::slice::from_ref(&ok),
            &actions
        )
        .is_ok());
        assert!(validate_filter_rule_input(
            &"阅".repeat(128),
            &FilterScope::All,
            std::slice::from_ref(&ok),
            &actions
        )
        .is_ok());
        assert_validation_err(
            "   ",
            &FilterScope::All,
            std::slice::from_ref(&ok),
            &actions,
        );
        assert_validation_err(
            &"阅".repeat(129),
            &FilterScope::All,
            std::slice::from_ref(&ok),
            &actions,
        );
        assert_validation_err("Name", &FilterScope::All, &[], &actions);
        let too_many = vec![ok.clone(); MAX_CONDITIONS_PER_RULE + 1];
        assert_validation_err("Name", &FilterScope::All, &too_many, &actions);
        assert!(validate_filter_rule_input(
            "Name",
            &FilterScope::All,
            &vec![ok.clone(); MAX_CONDITIONS_PER_RULE],
            &actions,
        )
        .is_ok());

        assert_validation_err(
            "Name",
            &FilterScope::All,
            &[cond(FilterField::Title, FilterOperator::Contains, "   ")],
            &actions,
        );
        assert_validation_err(
            "Name",
            &FilterScope::All,
            &[cond(
                FilterField::Title,
                FilterOperator::Contains,
                &"a".repeat(513),
            )],
            &actions,
        );
        assert!(validate_filter_rule_input(
            "Name",
            &FilterScope::All,
            &[cond(
                FilterField::Title,
                FilterOperator::Contains,
                &"a".repeat(512),
            )],
            &actions,
        )
        .is_ok());
        assert!(validate_filter_rule_input(
            "Name",
            &FilterScope::All,
            &[cond(FilterField::Title, FilterOperator::Contains, "[")],
            &actions,
        )
        .is_ok());

        assert_validation_err(
            "Name",
            &FilterScope::Folder {
                folder: "   ".into(),
            },
            std::slice::from_ref(&ok),
            &actions,
        );
        assert!(validate_filter_rule_input(
            "Name",
            &FilterScope::Folder {
                folder: " News ".into()
            },
            std::slice::from_ref(&ok),
            &actions,
        )
        .is_ok());

        assert_validation_err(
            "Name",
            &FilterScope::Sources { source_ids: vec![] },
            std::slice::from_ref(&ok),
            &actions,
        );
        let too_many_sources: Vec<String> =
            (0..=MAX_SCOPE_SOURCES).map(|i| format!("s{i}")).collect();
        assert_eq!(too_many_sources.len(), MAX_SCOPE_SOURCES + 1);
        assert_validation_err(
            "Name",
            &FilterScope::Sources {
                source_ids: too_many_sources,
            },
            std::slice::from_ref(&ok),
            &actions,
        );
        let max_sources: Vec<String> = (0..MAX_SCOPE_SOURCES).map(|i| format!("s{i}")).collect();
        assert!(validate_filter_rule_input(
            "Name",
            &FilterScope::Sources {
                source_ids: max_sources
            },
            std::slice::from_ref(&ok),
            &actions,
        )
        .is_ok());

        assert_validation_err(
            "Name",
            &FilterScope::All,
            std::slice::from_ref(&ok),
            &FilterRuleActions::default(),
        );
        assert_validation_err(
            "Name",
            &FilterScope::All,
            &[cond(
                FilterField::PlainText,
                FilterOperator::MatchesRegex,
                "[",
            )],
            &actions,
        );
        assert_validation_err(
            "Name",
            &FilterScope::All,
            &[cond(
                FilterField::PlainText,
                FilterOperator::NotMatchesRegex,
                "a{100000}",
            )],
            &actions,
        );
        assert!(validate_filter_rule_input(
            "Name",
            &FilterScope::All,
            &[cond_cs(
                FilterField::Title,
                FilterOperator::MatchesRegex,
                "Foo",
                true
            )],
            &actions,
        )
        .is_ok());
    }

    #[test]
    fn domain_is_uses_dot_boundary_not_substring() {
        let domain_rule = rule(
            "domain",
            10,
            FilterScope::All,
            FilterMatchMode::All,
            vec![cond(
                FilterField::Url,
                FilterOperator::DomainIs,
                "example.com",
            )],
            actions_read(Some(true)),
        );
        let compiled = CompiledFilterRuleSet::compile(&[domain_rule]);
        let hits = |url: &str| {
            let ctx = RuleEvalContext {
                canonical_url: Some(url),
                ..context()
            };
            compiled.evaluate(&ctx).mark_read == Some(true)
        };
        assert!(hits("https://example.com/posts/1"));
        assert!(hits("https://sub.example.com/posts/1"));
        assert!(hits("https://a.b.example.com/x"));
        assert!(hits("https://www.example.com/"));
        assert!(hits("http://SUB.Example.COM:8443/a"));
        assert!(hits("https://example.com."));
        assert!(!hits("https://evil-example.com/page"));
        assert!(!hits("https://notexample.com/page"));
        assert!(!hits("https://example.com.evil.com/page"));
        assert!(!hits("https://evil.com/example.com"));
        assert!(!hits("example.com/relative"));
        assert!(!hits(""));

        let cased_target = rule(
            "cased",
            1,
            FilterScope::All,
            FilterMatchMode::All,
            vec![cond_cs(
                FilterField::Url,
                FilterOperator::DomainIs,
                "Example.COM",
                true,
            )],
            actions_read(Some(true)),
        );
        let cased = CompiledFilterRuleSet::compile(&[cased_target]);
        let ctx = RuleEvalContext {
            canonical_url: Some("https://news.example.com/a"),
            ..context()
        };
        assert_eq!(cased.evaluate(&ctx).mark_read, Some(true));
    }

    #[test]
    fn cjk_keyword_regex_and_each_field() {
        let keyword = rule(
            "cjk",
            5,
            FilterScope::All,
            FilterMatchMode::All,
            vec![cond_cs(
                FilterField::Title,
                FilterOperator::Contains,
                "新闻",
                false,
            )],
            actions_read(Some(true)),
        );
        let sensitive = rule(
            "cs",
            4,
            FilterScope::All,
            FilterMatchMode::All,
            vec![cond_cs(
                FilterField::Title,
                FilterOperator::Contains,
                "News",
                true,
            )],
            FilterRuleActions {
                star: Some(true),
                ..FilterRuleActions::default()
            },
        );
        let regex_rule = rule(
            "re",
            3,
            FilterScope::All,
            FilterMatchMode::All,
            vec![cond(
                FilterField::Title,
                FilterOperator::MatchesRegex,
                "新闻",
            )],
            FilterRuleActions {
                read_later: Some(true),
                ..FilterRuleActions::default()
            },
        );
        let compiled = CompiledFilterRuleSet::compile(&[keyword, sensitive, regex_rule]);
        let ctx = RuleEvalContext {
            title: "今日新闻",
            ..context()
        };
        let planned = compiled.evaluate(&ctx);
        assert_eq!(planned.mark_read, Some(true));
        assert_eq!(planned.read_later, Some(true));
        assert_eq!(planned.star, None);
        assert_eq!(
            planned.matched_rule_ids,
            vec!["cjk".to_string(), "re".to_string()]
        );

        let english = RuleEvalContext {
            title: "Latest News",
            ..context()
        };
        let folded = rule(
            "fold",
            2,
            FilterScope::All,
            FilterMatchMode::All,
            vec![cond(FilterField::Title, FilterOperator::Contains, "NEWS")],
            actions_read(Some(true)),
        );
        let exact = rule(
            "exact",
            1,
            FilterScope::All,
            FilterMatchMode::All,
            vec![cond_cs(
                FilterField::Title,
                FilterOperator::Equals,
                "Latest News",
                true,
            )],
            actions_read(Some(false)),
        );
        let miss = rule(
            "miss",
            2,
            FilterScope::All,
            FilterMatchMode::All,
            vec![cond_cs(
                FilterField::Title,
                FilterOperator::Contains,
                "News",
                true,
            )],
            FilterRuleActions {
                star: Some(true),
                ..FilterRuleActions::default()
            },
        );
        // "Latest News".contains("News") is true when case-sensitive.
        let case_hit = CompiledFilterRuleSet::compile(&[miss]);
        assert_eq!(case_hit.evaluate(&english).star, Some(true));
        let case_miss = rule(
            "miss2",
            1,
            FilterScope::All,
            FilterMatchMode::All,
            vec![cond_cs(
                FilterField::Title,
                FilterOperator::Contains,
                "NEWS",
                true,
            )],
            actions_read(Some(true)),
        );
        assert!(CompiledFilterRuleSet::compile(&[case_miss])
            .evaluate(&english)
            .matched_rule_ids
            .is_empty());
        let both = CompiledFilterRuleSet::compile(&[folded, exact]);
        let planned = both.evaluate(&english);
        assert_eq!(
            planned.matched_rule_ids,
            vec!["fold".to_string(), "exact".to_string()]
        );
        assert_eq!(planned.mark_read, Some(true));

        let author_ctx = RuleEvalContext {
            title: "",
            summary: "",
            plain_text: "",
            author: Some("张三"),
            canonical_url: None,
            ..context()
        };
        let author_rule = rule(
            "author",
            1,
            FilterScope::All,
            FilterMatchMode::Any,
            vec![
                cond(FilterField::Author, FilterOperator::Equals, "张三"),
                cond(FilterField::Title, FilterOperator::Contains, "张三"),
            ],
            actions_read(Some(true)),
        );
        assert_eq!(
            CompiledFilterRuleSet::compile(&[author_rule])
                .evaluate(&author_ctx)
                .mark_read,
            Some(true)
        );
        let title_only = rule(
            "title-only",
            1,
            FilterScope::All,
            FilterMatchMode::All,
            vec![cond(FilterField::Title, FilterOperator::Contains, "张三")],
            actions_read(Some(true)),
        );
        assert!(CompiledFilterRuleSet::compile(&[title_only])
            .evaluate(&author_ctx)
            .matched_rule_ids
            .is_empty());

        let summary_rule = rule(
            "summary",
            1,
            FilterScope::All,
            FilterMatchMode::All,
            vec![cond(FilterField::Summary, FilterOperator::Contains, "概要")],
            actions_read(Some(true)),
        );
        let summary_ctx = RuleEvalContext {
            summary: "記事の概要",
            ..context()
        };
        assert_eq!(
            CompiledFilterRuleSet::compile(&[summary_rule])
                .evaluate(&summary_ctx)
                .mark_read,
            Some(true)
        );

        let body_rule = rule(
            "body",
            1,
            FilterScope::All,
            FilterMatchMode::All,
            vec![cond(
                FilterField::PlainText,
                FilterOperator::MatchesRegex,
                "本文",
            )],
            actions_read(Some(true)),
        );
        let body_ctx = RuleEvalContext {
            plain_text: "これは本文です",
            ..context()
        };
        assert_eq!(
            CompiledFilterRuleSet::compile(&[body_rule])
                .evaluate(&body_ctx)
                .mark_read,
            Some(true)
        );

        let any_text = rule(
            "any",
            1,
            FilterScope::All,
            FilterMatchMode::All,
            vec![cond(FilterField::AnyText, FilterOperator::Contains, "张三")],
            actions_read(Some(true)),
        );
        assert_eq!(
            CompiledFilterRuleSet::compile(&[any_text])
                .evaluate(&author_ctx)
                .mark_read,
            Some(true)
        );
        let absent = rule(
            "absent",
            1,
            FilterScope::All,
            FilterMatchMode::All,
            vec![cond(
                FilterField::AnyText,
                FilterOperator::NotContains,
                "不存在",
            )],
            actions_read(Some(true)),
        );
        assert_eq!(
            CompiledFilterRuleSet::compile(std::slice::from_ref(&absent))
                .evaluate(&author_ctx)
                .mark_read,
            Some(true)
        );
        let present = RuleEvalContext {
            title: "不存在",
            ..context()
        };
        assert!(CompiledFilterRuleSet::compile(&[absent])
            .evaluate(&present)
            .matched_rule_ids
            .is_empty());

        let negated = rule(
            "neg",
            1,
            FilterScope::All,
            FilterMatchMode::All,
            vec![cond(
                FilterField::Title,
                FilterOperator::NotMatchesRegex,
                "秘密",
            )],
            actions_read(Some(true)),
        );
        assert_eq!(
            CompiledFilterRuleSet::compile(std::slice::from_ref(&negated))
                .evaluate(&context())
                .mark_read,
            Some(true)
        );
        let secret = RuleEvalContext {
            title: "这是秘密",
            ..context()
        };
        assert!(CompiledFilterRuleSet::compile(&[negated])
            .evaluate(&secret)
            .matched_rule_ids
            .is_empty());
    }

    #[test]
    fn match_mode_scope_and_skipped_rules() {
        let both = vec![
            cond(FilterField::Title, FilterOperator::Contains, "alpha"),
            cond(FilterField::Title, FilterOperator::Contains, "beta"),
        ];
        let all_mode = rule(
            "all",
            1,
            FilterScope::All,
            FilterMatchMode::All,
            both.clone(),
            actions_read(Some(true)),
        );
        let any_mode = rule(
            "any",
            1,
            FilterScope::All,
            FilterMatchMode::Any,
            both,
            actions_read(Some(true)),
        );
        let partial = RuleEvalContext {
            title: "alpha only",
            ..context()
        };
        assert!(CompiledFilterRuleSet::compile(&[all_mode])
            .evaluate(&partial)
            .matched_rule_ids
            .is_empty());
        assert_eq!(
            CompiledFilterRuleSet::compile(&[any_mode])
                .evaluate(&partial)
                .mark_read,
            Some(true)
        );

        let folder_rule = rule(
            "folder",
            1,
            FilterScope::Folder {
                folder: "News".into(),
            },
            FilterMatchMode::All,
            vec![cond(FilterField::Title, FilterOperator::Contains, "Hello")],
            actions_read(Some(true)),
        );
        let compiled = CompiledFilterRuleSet::compile(&[folder_rule]);
        assert_eq!(compiled.evaluate(&context()).mark_read, Some(true));
        let other = RuleEvalContext {
            folder: Some("Other"),
            ..context()
        };
        assert!(compiled.evaluate(&other).matched_rule_ids.is_empty());
        let missing = RuleEvalContext {
            folder: None,
            ..context()
        };
        assert!(compiled.evaluate(&missing).matched_rule_ids.is_empty());

        let sources = rule(
            "sources",
            1,
            FilterScope::Sources {
                source_ids: vec!["src-a".into(), "src-1".into()],
            },
            FilterMatchMode::All,
            vec![cond(FilterField::Title, FilterOperator::Contains, "Hello")],
            actions_read(Some(true)),
        );
        let compiled = CompiledFilterRuleSet::compile(&[sources]);
        assert_eq!(compiled.evaluate(&context()).mark_read, Some(true));
        let other_source = RuleEvalContext {
            source_id: Some("src-z"),
            ..context()
        };
        assert!(compiled.evaluate(&other_source).matched_rule_ids.is_empty());
        let no_source = RuleEvalContext {
            source_id: None,
            ..context()
        };
        assert!(compiled.evaluate(&no_source).matched_rule_ids.is_empty());

        let mut disabled = rule(
            "off",
            100,
            FilterScope::All,
            FilterMatchMode::All,
            vec![cond(FilterField::Title, FilterOperator::Contains, "Hello")],
            actions_read(Some(true)),
        );
        disabled.enabled = false;
        let mut invalid = rule(
            "bad",
            90,
            FilterScope::All,
            FilterMatchMode::All,
            vec![cond(FilterField::Title, FilterOperator::Contains, "Hello")],
            actions_read(Some(false)),
        );
        invalid.validation_state = RuleValidationState::Invalid;
        let live = rule(
            "live",
            1,
            FilterScope::All,
            FilterMatchMode::All,
            vec![cond(FilterField::Title, FilterOperator::Contains, "Hello")],
            FilterRuleActions {
                star: Some(true),
                ..FilterRuleActions::default()
            },
        );
        let compiled = CompiledFilterRuleSet::compile(&[disabled, invalid, live]);
        let planned = compiled.evaluate(&context());
        assert_eq!(planned.matched_rule_ids, vec!["live".to_string()]);
        assert_eq!(planned.star, Some(true));
        assert_eq!(planned.mark_read, None);
    }

    #[test]
    fn compile_skips_regex_bomb_without_panic_and_keeps_siblings() {
        let bomb = rule(
            "bomb",
            100,
            FilterScope::All,
            FilterMatchMode::All,
            vec![cond(
                FilterField::Title,
                FilterOperator::MatchesRegex,
                "a{100000}",
            )],
            actions_read(Some(true)),
        );
        let ok = rule(
            "ok",
            1,
            FilterScope::All,
            FilterMatchMode::All,
            vec![cond(FilterField::Title, FilterOperator::Contains, "hello")],
            FilterRuleActions {
                star: Some(true),
                ..FilterRuleActions::default()
            },
        );
        let compiled = CompiledFilterRuleSet::compile(&[bomb, ok]);
        assert!(!compiled.is_empty());
        let ctx = RuleEvalContext {
            title: "hello",
            ..context()
        };
        let planned = compiled.evaluate(&ctx);
        assert_eq!(planned.matched_rule_ids, vec!["ok".to_string()]);
        assert_eq!(planned.star, Some(true));
        assert_eq!(planned.mark_read, None);
        assert!(CompiledFilterRuleSet::compile(&[]).is_empty());
    }

    #[test]
    fn priority_then_id_resolves_conflicts_and_caps_the_set() {
        let high = rule(
            "high",
            50,
            FilterScope::All,
            FilterMatchMode::All,
            vec![cond(FilterField::Title, FilterOperator::Contains, "Hello")],
            FilterRuleActions {
                mark_read: Some(true),
                override_view_mode: Some(ViewMode::Gallery),
                ..FilterRuleActions::default()
            },
        );
        let low = rule(
            "low",
            40,
            FilterScope::All,
            FilterMatchMode::All,
            vec![cond(FilterField::Title, FilterOperator::Contains, "Hello")],
            FilterRuleActions {
                mark_read: Some(false),
                star: Some(true),
                read_later: Some(false),
                override_view_mode: Some(ViewMode::Media),
            },
        );
        let planned = CompiledFilterRuleSet::compile(&[low, high]).evaluate(&context());
        assert_eq!(
            planned.matched_rule_ids,
            vec!["high".to_string(), "low".to_string()]
        );
        assert_eq!(planned.mark_read, Some(true));
        assert_eq!(planned.star, Some(true));
        assert_eq!(planned.read_later, Some(false));
        assert_eq!(planned.override_view_mode, Some(ViewMode::Gallery));
        assert_eq!(planned.winning_state_rule_id.as_deref(), Some("high"));
        assert_eq!(planned.winning_view_rule_id.as_deref(), Some("high"));

        let later_view = rule(
            "view",
            60,
            FilterScope::All,
            FilterMatchMode::All,
            vec![cond(FilterField::Title, FilterOperator::Contains, "Hello")],
            FilterRuleActions {
                override_view_mode: Some(ViewMode::Social),
                ..FilterRuleActions::default()
            },
        );
        let state = rule(
            "state",
            30,
            FilterScope::All,
            FilterMatchMode::All,
            vec![cond(FilterField::Title, FilterOperator::Contains, "Hello")],
            actions_read(Some(true)),
        );
        let planned = CompiledFilterRuleSet::compile(&[state, later_view]).evaluate(&context());
        assert_eq!(planned.override_view_mode, Some(ViewMode::Social));
        assert_eq!(planned.mark_read, Some(true));
        assert_eq!(planned.winning_view_rule_id.as_deref(), Some("view"));
        assert_eq!(planned.winning_state_rule_id.as_deref(), Some("state"));
        assert_eq!(
            planned.matched_rule_ids,
            vec!["view".to_string(), "state".to_string()]
        );

        let tie_b = rule(
            "m",
            10,
            FilterScope::All,
            FilterMatchMode::All,
            vec![cond(FilterField::Title, FilterOperator::Contains, "Hello")],
            actions_read(Some(false)),
        );
        let tie_a = rule(
            "a",
            10,
            FilterScope::All,
            FilterMatchMode::All,
            vec![cond(FilterField::Title, FilterOperator::Contains, "Hello")],
            actions_read(Some(true)),
        );
        let planned = CompiledFilterRuleSet::compile(&[tie_b, tie_a]).evaluate(&context());
        assert_eq!(planned.mark_read, Some(true));
        assert_eq!(planned.winning_state_rule_id.as_deref(), Some("a"));
        assert_eq!(
            planned.matched_rule_ids,
            vec!["a".to_string(), "m".to_string()]
        );

        let mut rules = Vec::new();
        rules.push(rule(
            "low-priority",
            0,
            FilterScope::All,
            FilterMatchMode::All,
            vec![cond(FilterField::Title, FilterOperator::Contains, "kept")],
            FilterRuleActions {
                star: Some(true),
                ..FilterRuleActions::default()
            },
        ));
        for index in 0..(MAX_RULES_PER_USER - 1) {
            rules.push(rule(
                &format!("mid-{index:04}"),
                10,
                FilterScope::All,
                FilterMatchMode::All,
                vec![cond(FilterField::Title, FilterOperator::Contains, "kept")],
                actions_read(Some(true)),
            ));
        }
        rules.push(rule(
            "high-last",
            100,
            FilterScope::All,
            FilterMatchMode::All,
            vec![cond(FilterField::Title, FilterOperator::Contains, "kept")],
            FilterRuleActions {
                read_later: Some(true),
                ..FilterRuleActions::default()
            },
        ));
        assert_eq!(rules.len(), MAX_RULES_PER_USER + 1);
        let ctx = RuleEvalContext {
            title: "kept",
            ..context()
        };
        let planned = CompiledFilterRuleSet::compile(&rules).evaluate(&ctx);
        assert_eq!(planned.matched_rule_ids.len(), MAX_RULES_PER_USER);
        assert!(!planned
            .matched_rule_ids
            .iter()
            .any(|id| id == "low-priority"));
        assert_eq!(planned.matched_rule_ids[0], "high-last");
        assert_eq!(planned.read_later, Some(true));
        assert_eq!(planned.mark_read, Some(true));
        assert_eq!(planned.star, None);
        assert_eq!(planned.winning_state_rule_id.as_deref(), Some("high-last"));
    }

    #[test]
    fn truncates_haystacks_on_utf8_boundary() {
        assert_eq!(truncate_utf8("新闻", 100), "新闻");
        assert_eq!(truncate_utf8("测", 0), "");
        assert_eq!(truncate_utf8("测", 1), "");
        assert_eq!(truncate_utf8("测", 3), "测");

        let cut = format!("{}测TAIL", "a".repeat(MAX_EVAL_TEXT_BYTES - 1));
        let truncated = truncate_utf8(&cut, MAX_EVAL_TEXT_BYTES);
        assert_eq!(truncated.len(), MAX_EVAL_TEXT_BYTES - 1);
        assert!(!truncated.contains('测'));
        assert!(truncated.is_char_boundary(truncated.len()));

        let prefix = format!("新闻{}", "x".repeat(80_000));
        let prefix_rule = rule(
            "prefix",
            1,
            FilterScope::All,
            FilterMatchMode::All,
            vec![cond(
                FilterField::PlainText,
                FilterOperator::Contains,
                "新闻",
            )],
            actions_read(Some(true)),
        );
        let prefix_ctx = RuleEvalContext {
            plain_text: &prefix,
            ..context()
        };
        assert_eq!(
            CompiledFilterRuleSet::compile(&[prefix_rule])
                .evaluate(&prefix_ctx)
                .mark_read,
            Some(true)
        );

        let suffix = format!("{}新闻", "x".repeat(80_000));
        let suffix_rule = rule(
            "suffix",
            1,
            FilterScope::All,
            FilterMatchMode::All,
            vec![cond(FilterField::Title, FilterOperator::Contains, "新闻")],
            actions_read(Some(true)),
        );
        let suffix_ctx = RuleEvalContext {
            title: &suffix,
            ..context()
        };
        assert!(CompiledFilterRuleSet::compile(&[suffix_rule])
            .evaluate(&suffix_ctx)
            .matched_rule_ids
            .is_empty());
    }

    type StateFields = (Option<bool>, Option<bool>, Option<bool>, Option<String>);

    fn state_of(commands: &[DomainCommand]) -> Option<StateFields> {
        let mut found = None;
        for command in commands {
            if let DomainCommand::SetDocumentState {
                document_id,
                is_read,
                is_starred,
                read_later,
                progress_observed_at,
                cursor,
                rule_id,
            } = command
            {
                assert_eq!(document_id, "doc-1");
                assert!(progress_observed_at.is_none());
                assert!(cursor.is_none());
                assert!(found.is_none());
                found = Some((*is_read, *is_starred, *read_later, rule_id.clone()));
            }
        }
        found
    }

    fn view_of(commands: &[DomainCommand]) -> Option<(Option<ViewMode>, Option<String>)> {
        let mut found = None;
        for command in commands {
            if let DomainCommand::SetDocumentViewMode {
                document_id,
                view_mode_override,
                rule_id,
            } = command
            {
                assert_eq!(document_id, "doc-1");
                assert!(found.is_none());
                found = Some((*view_mode_override, rule_id.clone()));
            }
        }
        found
    }

    #[test]
    fn ingest_ignores_explicit_unread_and_manual_emits_diffs_only() {
        let mark = rule(
            "mark",
            20,
            FilterScope::All,
            FilterMatchMode::All,
            vec![cond(FilterField::Title, FilterOperator::Contains, "Hello")],
            FilterRuleActions {
                mark_read: Some(true),
                star: Some(true),
                override_view_mode: Some(ViewMode::Briefing),
                ..FilterRuleActions::default()
            },
        );
        let compiled = CompiledFilterRuleSet::compile(&[mark]);
        let ingest = plan_ingest_rule_commands(&compiled, &context());
        assert_eq!(ingest.len(), 2);
        assert_eq!(
            state_of(&ingest),
            Some((Some(true), Some(true), None, Some("mark".into())))
        );
        assert_eq!(
            view_of(&ingest),
            Some((Some(ViewMode::Briefing), Some("mark".into())))
        );

        let unread_only = rule(
            "unread",
            10,
            FilterScope::All,
            FilterMatchMode::All,
            vec![cond(FilterField::Title, FilterOperator::Contains, "Hello")],
            actions_read(Some(false)),
        );
        let compiled = CompiledFilterRuleSet::compile(&[unread_only]);
        assert!(plan_ingest_rule_commands(&compiled, &context()).is_empty());
        let manual_clear =
            plan_manual_rule_commands(&compiled, &context(), true, false, false, None);
        assert_eq!(
            state_of(&manual_clear),
            Some((Some(false), None, None, Some("unread".into())))
        );
        assert!(view_of(&manual_clear).is_none());
        let already_unread =
            plan_manual_rule_commands(&compiled, &context(), false, false, false, None);
        assert!(already_unread.is_empty());

        let mixed = rule(
            "mixed",
            30,
            FilterScope::All,
            FilterMatchMode::All,
            vec![cond(FilterField::Title, FilterOperator::Contains, "Hello")],
            FilterRuleActions {
                mark_read: Some(false),
                star: Some(false),
                read_later: Some(true),
                override_view_mode: Some(ViewMode::Gallery),
            },
        );
        let lower_true = rule(
            "lower-true",
            1,
            FilterScope::All,
            FilterMatchMode::All,
            vec![cond(FilterField::Title, FilterOperator::Contains, "Hello")],
            actions_read(Some(true)),
        );
        let compiled = CompiledFilterRuleSet::compile(&[lower_true, mixed]);
        let ingest = plan_ingest_rule_commands(&compiled, &context());
        assert_eq!(
            state_of(&ingest),
            Some((None, Some(false), Some(true), Some("mixed".into())))
        );
        assert_eq!(compiled.evaluate(&context()).mark_read, Some(false));

        let manual = plan_manual_rule_commands(
            &compiled,
            &context(),
            false,
            false,
            true,
            Some(ViewMode::Gallery),
        );
        assert!(
            manual.is_empty(),
            "unchanged read, star, later, and view emit nothing"
        );

        let manual_diff = plan_manual_rule_commands(
            &compiled,
            &context(),
            true,
            true,
            false,
            Some(ViewMode::Article),
        );
        assert_eq!(manual_diff.len(), 2);
        assert_eq!(
            state_of(&manual_diff),
            Some((Some(false), Some(false), Some(true), Some("mixed".into())))
        );
        assert_eq!(
            view_of(&manual_diff),
            Some((Some(ViewMode::Gallery), Some("mixed".into())))
        );

        let view_only = rule(
            "view-only",
            5,
            FilterScope::All,
            FilterMatchMode::All,
            vec![cond(FilterField::Title, FilterOperator::Contains, "Hello")],
            FilterRuleActions {
                override_view_mode: Some(ViewMode::Media),
                ..FilterRuleActions::default()
            },
        );
        let compiled = CompiledFilterRuleSet::compile(&[view_only]);
        let ingest = plan_ingest_rule_commands(&compiled, &context());
        assert!(state_of(&ingest).is_none());
        assert_eq!(
            view_of(&ingest),
            Some((Some(ViewMode::Media), Some("view-only".into())))
        );
        let same_view = plan_manual_rule_commands(
            &compiled,
            &context(),
            false,
            false,
            false,
            Some(ViewMode::Media),
        );
        assert!(same_view.is_empty());

        let no_match = RuleEvalContext {
            title: "unrelated",
            ..context()
        };
        assert!(plan_ingest_rule_commands(&compiled, &no_match).is_empty());
        assert!(plan_manual_rule_commands(
            &compiled,
            &no_match,
            true,
            true,
            true,
            Some(ViewMode::Social),
        )
        .is_empty());
    }
}
