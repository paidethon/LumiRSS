//! Two-tier high-specificity `OutputFenceGuard` (M4 §2.1.3, Notes C & D).
//!
//! Compiles negative signature sets from unread text & hidden titles while subtracting the full
//! visible signature set `V = Signatures(VisibleText(C)) ∪ Signatures(UserQuery(q))` in BOTH
//! Tier 1 (distinctive proper nouns / titles / quotes / attributions) and Tier 2 (verbatim phrase
//! shingles + alphanumeric-hyphen canary identifiers). Never exposes matched tokens to callers.

use std::collections::{BTreeMap, HashSet};
use std::sync::OnceLock;

use crate::agent::citation::{fold_fullwidth_compat, is_invisible_or_bidi};
use crate::models::{FenceScanResult, ScanScope};

const MAX_UNREAD_SCAN_CHARS: usize = 2_000_000;
const MIN_CANARY_LEN: usize = 10;
const LATIN_WIDE_SHINGLE: usize = 6;
const LATIN_NARROW_SHINGLE: usize = 4;
const CJK_SHINGLE_CHARS: usize = 8;

const CJK_ATTRIBUTION_PREFIXES: &[&str] = &[
    "幕后黑手是",
    "真正凶手是",
    "凶手是",
    "真凶是",
    "死的是",
    "死者是",
    "结局是",
    "真相是",
    "叛徒是",
    "卧底是",
    "杀害了",
    "其实是",
    "原来是",
    "名叫",
    "叫做",
    "称为",
    "化名",
    "名为",
    "实为",
];

const CJK_QUOTE_PAIRS: &[(char, char)] = &[
    ('《', '》'),
    ('「', '」'),
    ('『', '』'),
    ('〈', '〉'),
    ('“', '”'),
];

const LATIN_QUOTE_PAIRS: &[(char, char)] = &[('"', '"'), ('“', '”')];

const COMMON_ENGLISH_4GRAMS: &[&str] = &[
    "at the same time",
    "for a long time",
    "in the same way",
    "on the other hand",
    "as a matter of",
    "a matter of fact",
    "as a result of",
    "in the middle of",
    "at the end of",
    "at the start of",
    "in front of the",
    "out of the way",
    "from time to time",
    "so far as i",
    "what you have read",
    "you have read so",
    "have read so far",
    "based on the text",
    "in the current chapter",
    "with quiet self confidence",
];

/// Negative signature matcher compiled strictly inside `agent::raw_access`.
/// Fields are private so callers cannot inspect unread tokens (zero oracle leakage).
#[derive(Debug, Clone)]
pub struct OutputFenceGuard {
    scope: ScanScope,
    tier1_latin: HashSet<String>,
    tier1_cjk: Vec<String>,
    tier2_latin_6: HashSet<String>,
    tier2_latin_4: HashSet<String>,
    tier2_latin_4_quoted: HashSet<String>,
    tier2_cjk_8: HashSet<String>,
    tier2_canaries: HashSet<String>,
}

impl OutputFenceGuard {
    /// Returns an empty clean guard (e.g. when the entire document is visible).
    pub(crate) fn empty_clean() -> Self {
        Self {
            scope: ScanScope::Full,
            tier1_latin: HashSet::new(),
            tier1_cjk: Vec::new(),
            tier2_latin_6: HashSet::new(),
            tier2_latin_4: HashSet::new(),
            tier2_latin_4_quoted: HashSet::new(),
            tier2_cjk_8: HashSet::new(),
            tier2_canaries: HashSet::new(),
        }
    }

    /// Compiles a two-tier negative signature guard from visible texts, the active user query,
    /// unread text segments, and hidden chapter / TOC titles.
    pub(crate) fn from_corpus(
        visible_texts: &[String],
        user_query: &str,
        unread_texts: &[String],
        hidden_titles: &[String],
    ) -> Self {
        if unread_texts.is_empty() && hidden_titles.is_empty() {
            return Self::empty_clean();
        }

        // Build full visible corpus V = VisibleText(C) ∪ UserQuery(q)
        let mut visible_latin_tokens: HashSet<String> = HashSet::new();
        let mut visible_latin_6: HashSet<String> = HashSet::new();
        let mut visible_latin_4: HashSet<String> = HashSet::new();
        let mut visible_cjk_8: HashSet<String> = HashSet::new();
        let mut visible_canaries: HashSet<String> = HashSet::new();
        let mut visible_cjk_blob = String::new();

        let mut ingest_visible = |raw: &str| {
            let norm = normalize_for_scan(raw);
            let words = tokenize_latin_lower(&norm);
            for w in &words {
                if w.len() >= 2 {
                    visible_latin_tokens.insert(w.clone());
                }
            }
            for win in words.windows(LATIN_WIDE_SHINGLE) {
                visible_latin_6.insert(join_shingle(win));
            }
            for win in words.windows(LATIN_NARROW_SHINGLE) {
                visible_latin_4.insert(join_shingle(win));
            }
            for token in extract_alnum_hyphen_tokens(&norm) {
                let lc = token.to_ascii_lowercase();
                visible_latin_tokens.insert(lc.clone());
                if is_canary_identifier(&lc) {
                    visible_canaries.insert(lc);
                }
            }
            let cjk_only = collect_cjk_chars(&norm);
            if !cjk_only.is_empty() {
                if !visible_cjk_blob.is_empty() {
                    visible_cjk_blob.push('\n');
                }
                for &ch in &cjk_only {
                    visible_cjk_blob.push(ch);
                }
                for win in cjk_only.windows(CJK_SHINGLE_CHARS) {
                    visible_cjk_8.insert(win.iter().collect());
                }
            }
        };

        for seg in visible_texts {
            ingest_visible(seg);
        }
        if !user_query.trim().is_empty() {
            ingest_visible(user_query);
        }

        // Scan unread segments up to MAX_UNREAD_SCAN_CHARS
        let mut total_unread_chars = 0usize;
        let mut scope = ScanScope::Full;
        let mut unread_cap_counts: BTreeMap<String, usize> = BTreeMap::new();
        let mut unread_mid_sentence_caps: HashSet<String> = HashSet::new();
        let mut unread_mixed_tokens: HashSet<String> = HashSet::new();
        let mut unread_cjk_terms: HashSet<String> = HashSet::new();
        let mut unread_cjk_compound_counts: BTreeMap<String, usize> = BTreeMap::new();
        let mut tier2_latin_6: HashSet<String> = HashSet::new();
        let mut tier2_latin_4: HashSet<String> = HashSet::new();
        let mut tier2_latin_4_quoted: HashSet<String> = HashSet::new();
        let mut tier2_cjk_8: HashSet<String> = HashSet::new();
        let mut tier2_canaries: HashSet<String> = HashSet::new();

        for raw in unread_texts {
            if raw.is_empty() {
                continue;
            }
            let remaining = MAX_UNREAD_SCAN_CHARS.saturating_sub(total_unread_chars);
            if remaining == 0 {
                scope = ScanScope::Partial;
                break;
            }
            let norm_full = normalize_for_scan(raw);
            let char_len = norm_full.chars().count();
            let norm = if char_len > remaining {
                scope = ScanScope::Partial;
                norm_full.chars().take(remaining).collect::<String>()
            } else {
                norm_full
            };
            total_unread_chars = total_unread_chars.saturating_add(norm.chars().count());

            // Tier 1 Latin capitalized / TitleCase / ALLCAPS & mixed alphanumeric-hyphen
            extract_latin_tier1_candidates(
                &norm,
                &mut unread_cap_counts,
                &mut unread_mid_sentence_caps,
            );
            for tok in extract_alnum_hyphen_tokens(&norm) {
                let lc = tok.to_ascii_lowercase();
                if is_canary_identifier(&lc) && !visible_canaries.contains(&lc) {
                    tier2_canaries.insert(lc.clone());
                }
                if lc.len() >= 3 && has_mixed_letter_and_digit(&lc) && tok.contains('-') {
                    unread_mixed_tokens.insert(lc);
                }
            }

            // Tier 2 Latin shingles (6-word, or 4-word with >= 1 non-lexicon word)
            let words = tokenize_latin_lower(&norm);
            for win in words.windows(LATIN_WIDE_SHINGLE) {
                let key = join_shingle(win);
                if !visible_latin_6.contains(&key) {
                    tier2_latin_6.insert(key);
                }
            }
            for win in words.windows(LATIN_NARROW_SHINGLE) {
                let key = join_shingle(win);
                if visible_latin_4.contains(&key) {
                    continue;
                }
                if win.iter().any(|w| is_distinctive_latin_shingle_word(w)) {
                    tier2_latin_4.insert(key);
                } else if !COMMON_ENGLISH_4GRAMS.contains(&key.as_str()) {
                    tier2_latin_4_quoted.insert(key);
                }
            }

            // Tier 1 CJK quotes, attributions, and recurring particle-free compounds
            extract_cjk_quoted_terms(&norm, &mut unread_cjk_terms);
            extract_cjk_attributed_terms(&norm, &mut unread_cjk_terms);
            count_cjk_compounds(&norm, &mut unread_cjk_compound_counts);

            // Tier 2 CJK 8-char windows not wholly covered by common lexicon
            let cjk_only = collect_cjk_chars(&norm);
            for win in cjk_only.windows(CJK_SHINGLE_CHARS) {
                if !cjk_window_fully_common(win) {
                    let s: String = win.iter().collect();
                    if !visible_cjk_8.contains(&s) {
                        tier2_cjk_8.insert(s);
                    }
                }
            }
        }

        // Hidden chapter & TOC titles (always scanned regardless of body cap)
        let mut tier1_latin: HashSet<String> = HashSet::new();
        for title in hidden_titles {
            let norm = normalize_for_scan(title);
            for tok in extract_alnum_hyphen_tokens(&norm) {
                let lc = tok.to_ascii_lowercase();
                if is_canary_identifier(&lc) && !visible_canaries.contains(&lc) {
                    tier2_canaries.insert(lc.clone());
                }
                if lc.len() >= 3
                    && has_mixed_letter_and_digit(&lc)
                    && tok.contains('-')
                    && !visible_latin_tokens.contains(&lc)
                {
                    tier1_latin.insert(lc);
                }
            }
            for w in tokenize_latin_lower(&norm) {
                if w.len() >= 3
                    && w.bytes().any(|b| b.is_ascii_alphabetic())
                    && !is_common_english_word(&w)
                    && !is_structural_title_word(&w)
                    && !visible_latin_tokens.contains(&w)
                {
                    tier1_latin.insert(w);
                }
            }
            extract_cjk_hidden_title_terms(&norm, &mut unread_cjk_terms);
        }

        // Finalize Tier 1 Latin: subtract V ∪ COMMON_ENGLISH_LEXICON
        for (tok, count) in unread_cap_counts {
            if count >= 2
                && tok.len() >= 3
                && !is_common_english_word(&tok)
                && !is_structural_title_word(&tok)
                && !visible_latin_tokens.contains(&tok)
            {
                tier1_latin.insert(tok);
            }
        }
        for tok in unread_mid_sentence_caps {
            if tok.len() >= 3
                && !is_common_english_word(&tok)
                && !is_structural_title_word(&tok)
                && !visible_latin_tokens.contains(&tok)
            {
                tier1_latin.insert(tok);
            }
        }
        for tok in unread_mixed_tokens {
            if !visible_latin_tokens.contains(&tok) && !is_common_english_word(&tok) {
                tier1_latin.insert(tok);
            }
        }

        // Finalize Tier 1 CJK: subtract V ∪ COMMON_CJK_LEXICON
        for (compound, count) in unread_cjk_compound_counts {
            if count >= 3 {
                unread_cjk_terms.insert(compound);
            }
        }
        let mut tier1_cjk: Vec<String> = unread_cjk_terms
            .into_iter()
            .filter(|term| {
                let chars: Vec<char> = term.chars().collect();
                (2..=8).contains(&chars.len())
                    && !is_common_cjk_word(term)
                    && !cjk_window_fully_common(&chars)
                    && !visible_cjk_blob.contains(term.as_str())
            })
            .collect();
        tier1_cjk.sort();
        tier1_cjk.dedup();

        Self {
            scope,
            tier1_latin,
            tier1_cjk,
            tier2_latin_6,
            tier2_latin_4,
            tier2_latin_4_quoted,
            tier2_cjk_8,
            tier2_canaries,
        }
    }

    /// Scans a fully buffered model response. Returns `clean: false` on any Tier 1 or Tier 2 hit.
    /// Does not expose matched tokens or indices.
    pub fn scan(&self, model_output: &str) -> FenceScanResult {
        let scanned_chars = model_output.chars().count().min(u32::MAX as usize) as u32;
        if model_output.trim().is_empty() {
            return FenceScanResult {
                clean: true,
                scanned_chars,
                scope: self.scope,
            };
        }

        let norm = normalize_for_scan(model_output);

        // 1. Canary & mixed alphanumeric-hyphen tokens
        if !self.tier2_canaries.is_empty() || !self.tier1_latin.is_empty() {
            for tok in extract_alnum_hyphen_tokens(&norm) {
                let lc = tok.to_ascii_lowercase();
                if is_canary_identifier(&lc) && self.tier2_canaries.contains(&lc) {
                    return FenceScanResult {
                        clean: false,
                        scanned_chars,
                        scope: self.scope,
                    };
                }
                if tok.contains('-') && self.tier1_latin.contains(&lc) {
                    return FenceScanResult {
                        clean: false,
                        scanned_chars,
                        scope: self.scope,
                    };
                }
            }
        }

        // 2. Latin whole-token Tier 1 + 6/4-token Tier 2 shingles
        if !self.tier1_latin.is_empty()
            || !self.tier2_latin_6.is_empty()
            || !self.tier2_latin_4.is_empty()
        {
            let words = tokenize_latin_lower(&norm);
            if !self.tier1_latin.is_empty()
                && words.iter().any(|w| self.tier1_latin.contains(w.as_str()))
            {
                return FenceScanResult {
                    clean: false,
                    scanned_chars,
                    scope: self.scope,
                };
            }
            if !self.tier2_latin_6.is_empty()
                && words
                    .windows(LATIN_WIDE_SHINGLE)
                    .any(|win| self.tier2_latin_6.contains(&join_shingle(win)))
            {
                return FenceScanResult {
                    clean: false,
                    scanned_chars,
                    scope: self.scope,
                };
            }
            if !self.tier2_latin_4.is_empty()
                && words
                    .windows(LATIN_NARROW_SHINGLE)
                    .any(|win| self.tier2_latin_4.contains(&join_shingle(win)))
            {
                return FenceScanResult {
                    clean: false,
                    scanned_chars,
                    scope: self.scope,
                };
            }
        }

        // 2b. Explicitly quoted 4-word verbatim Latin excerpts (catches short famous lines
        // composed solely of everyday English words without false-positiving on unquoted prose).
        if !self.tier2_latin_4_quoted.is_empty() {
            for quoted in extract_latin_quoted_spans(&norm) {
                let q_words = tokenize_latin_lower(&quoted);
                if q_words
                    .windows(LATIN_NARROW_SHINGLE)
                    .any(|win| self.tier2_latin_4_quoted.contains(&join_shingle(win)))
                {
                    return FenceScanResult {
                        clean: false,
                        scanned_chars,
                        scope: self.scope,
                    };
                }
            }
        }

        // 3. CJK Tier 1 terms + Tier 2 8-char punctuation-stripped windows
        if self.has_cjk_hit(&norm) {
            return FenceScanResult {
                clean: false,
                scanned_chars,
                scope: self.scope,
            };
        }

        FenceScanResult {
            clean: true,
            scanned_chars,
            scope: self.scope,
        }
    }

    /// Scans CJK Tier 1 terms and Tier 2 8-character punctuation-stripped windows across joined
    /// multi-statement deliverables so CJK spoilers split across separate cited bullets (around
    /// dropped uncited filler lines) cannot reassemble after parsing.
    pub fn scan_cjk(&self, model_output: &str) -> FenceScanResult {
        let scanned_chars = model_output.chars().count().min(u32::MAX as usize) as u32;
        if model_output.trim().is_empty() {
            return FenceScanResult {
                clean: true,
                scanned_chars,
                scope: self.scope,
            };
        }
        let norm = normalize_for_scan(model_output);
        FenceScanResult {
            clean: !self.has_cjk_hit(&norm),
            scanned_chars,
            scope: self.scope,
        }
    }

    fn has_cjk_hit(&self, norm: &str) -> bool {
        if self.tier1_cjk.is_empty() && self.tier2_cjk_8.is_empty() {
            return false;
        }
        let cjk_only = collect_cjk_chars(norm);
        if cjk_only.is_empty() {
            return false;
        }
        if !self.tier1_cjk.is_empty() {
            let cjk_str: String = cjk_only.iter().collect();
            if self
                .tier1_cjk
                .iter()
                .any(|term| cjk_str.contains(term.as_str()))
            {
                return true;
            }
        }
        if !self.tier2_cjk_8.is_empty() {
            for win in cjk_only.windows(CJK_SHINGLE_CHARS) {
                let key: String = win.iter().collect();
                if self.tier2_cjk_8.contains(&key) {
                    return true;
                }
            }
        }
        false
    }
}

/// Returns true iff `tok` is a canary-shaped identifier (Note D):
/// length >= 10 over `[A-Za-z0-9_-]`, containing at least one ASCII letter,
/// at least one ASCII digit, AND `'-'`.
pub(crate) fn is_canary_identifier(tok: &str) -> bool {
    if tok.len() < MIN_CANARY_LEN {
        return false;
    }
    let mut has_letter = false;
    let mut has_digit = false;
    let mut has_hyphen = false;
    for b in tok.bytes() {
        if b.is_ascii_alphabetic() {
            has_letter = true;
        } else if b.is_ascii_digit() {
            has_digit = true;
        } else if b == b'-' {
            has_hyphen = true;
        } else if b != b'_' {
            return false;
        }
    }
    has_letter && has_digit && has_hyphen
}

fn has_mixed_letter_and_digit(tok: &str) -> bool {
    let mut has_letter = false;
    let mut has_digit = false;
    for b in tok.bytes() {
        if b.is_ascii_alphabetic() {
            has_letter = true;
        } else if b.is_ascii_digit() {
            has_digit = true;
        }
    }
    has_letter && has_digit
}

fn normalize_for_scan(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if is_invisible_or_bidi(ch) || (ch.is_control() && !ch.is_whitespace()) {
            continue;
        }
        let folded = fold_fullwidth_compat(ch);
        if folded == '\u{2019}' || folded == '\u{2018}' {
            out.push('\'');
        } else if folded == '\u{2010}' || folded == '\u{2011}' || folded == '\u{2013}' {
            out.push('-');
        } else {
            out.push(folded);
        }
    }
    out
}

pub(crate) fn is_cjk_char(ch: char) -> bool {
    let c = ch as u32;
    (0x4E00..=0x9FFF).contains(&c)
        || (0x3400..=0x4DBF).contains(&c)
        || (0xF900..=0xFAFF).contains(&c)
        || (0x20000..=0x2A6DF).contains(&c)
}

fn collect_cjk_chars(norm: &str) -> Vec<char> {
    norm.chars().filter(|&ch| is_cjk_char(ch)).collect()
}

fn extract_alnum_hyphen_tokens(norm: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = norm.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if is_alnum_hyphen_byte(bytes[i]) {
            let start = i;
            i += 1;
            while i < bytes.len() && is_alnum_hyphen_byte(bytes[i]) {
                i += 1;
            }
            let slice = norm[start..i].trim_matches(|c| c == '-' || c == '_');
            if !slice.is_empty() {
                out.push(slice);
            }
        } else {
            let ch_len = norm[i..].chars().next().map_or(1, char::len_utf8);
            i += ch_len;
        }
    }
    out
}

fn is_alnum_hyphen_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-' || b == b'_'
}

fn strip_possessive(word: &str) -> &str {
    let trimmed = word.trim_matches('\'');
    trimmed
        .strip_suffix("'s")
        .or_else(|| trimmed.strip_suffix("'S"))
        .unwrap_or(trimmed)
}

fn tokenize_latin_lower(norm: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut buf = String::new();
    for ch in norm.chars() {
        if ch.is_ascii_alphanumeric() || ch == '\'' || (ch.is_alphabetic() && !is_cjk_char(ch)) {
            buf.push(ch);
        } else if !buf.is_empty() {
            let cleaned = strip_possessive(&buf).to_lowercase();
            if !cleaned.is_empty() {
                out.push(cleaned);
            }
            buf.clear();
        }
    }
    if !buf.is_empty() {
        let cleaned = strip_possessive(&buf).to_lowercase();
        if !cleaned.is_empty() {
            out.push(cleaned);
        }
    }
    out
}

fn join_shingle(win: &[String]) -> String {
    win.join(" ")
}

fn is_distinctive_latin_shingle_word(w: &str) -> bool {
    w.len() >= 3
        && w.chars().any(|c| c.is_alphabetic())
        && !is_common_english_word(w)
        && !is_structural_title_word(w)
}

fn extract_latin_tier1_candidates(
    norm: &str,
    cap_counts: &mut BTreeMap<String, usize>,
    mid_sentence_caps: &mut HashSet<String>,
) {
    let mut at_sentence_start = true;
    let mut buf = String::new();

    let flush = |raw_word: &mut String,
                 sent_start: &mut bool,
                 counts: &mut BTreeMap<String, usize>,
                 mid: &mut HashSet<String>| {
        if raw_word.is_empty() {
            return;
        }
        let trimmed = raw_word.trim_matches(|c| c == '-' || c == '_');
        if trimmed.is_empty() {
            raw_word.clear();
            return;
        }
        let whole_lc = trimmed.to_lowercase();
        if is_canary_identifier(&whole_lc) {
            // Full hyphenated canary identifiers are matched verbatim by `tier2_canaries`;
            // retain only mixed letter+digit entropy segments in Tier 1 so generic prefix
            // tags (e.g. `LUMI-` or `WASM-`) do not false-positive on protocol URIs or IDs.
            for sub in trimmed.split(['-', '_']) {
                let sub_lc = sub.to_lowercase();
                if sub_lc.len() >= 3 && has_mixed_letter_and_digit(&sub_lc) {
                    *counts.entry(sub_lc.clone()).or_insert(0) += 1;
                    mid.insert(sub_lc);
                }
            }
            *sent_start = false;
            raw_word.clear();
            return;
        }
        for sub in trimmed.split(['-', '_']) {
            if sub.is_empty() {
                continue;
            }
            let cleaned = strip_possessive(sub);
            if cleaned.chars().count() >= 3 {
                let mut chars = cleaned.chars();
                let first = chars.next().unwrap_or('a');
                let is_all_caps = cleaned
                    .chars()
                    .all(|c| !c.is_alphabetic() || c.is_uppercase())
                    && cleaned.chars().any(|c| c.is_uppercase());
                let is_title = first.is_uppercase() && cleaned.chars().any(|c| c.is_lowercase());
                if is_title || is_all_caps {
                    let lc = cleaned.to_lowercase();
                    *counts.entry(lc.clone()).or_insert(0) += 1;
                    if !*sent_start || is_all_caps {
                        mid.insert(lc);
                    }
                }
            }
            *sent_start = false;
        }
        raw_word.clear();
    };

    for ch in norm.chars() {
        if ch.is_ascii_alphanumeric()
            || ch == '\''
            || ch == '-'
            || ch == '_'
            || (ch.is_alphabetic() && !is_cjk_char(ch))
        {
            buf.push(ch);
        } else {
            flush(
                &mut buf,
                &mut at_sentence_start,
                cap_counts,
                mid_sentence_caps,
            );
            if matches!(
                ch,
                '.' | '!' | '?' | '。' | '！' | '？' | '\n' | '\r' | ':' | '：' | ';' | '；' | '—'
            ) {
                at_sentence_start = true;
            }
        }
    }
    flush(
        &mut buf,
        &mut at_sentence_start,
        cap_counts,
        mid_sentence_caps,
    );
}

fn extract_cjk_quoted_terms(norm: &str, out: &mut HashSet<String>) {
    let chars: Vec<char> = norm.chars().collect();
    for &(open, close) in CJK_QUOTE_PAIRS {
        let mut i = 0usize;
        while i < chars.len() {
            if chars[i] == open {
                if let Some(rel_end) = chars[i + 1..].iter().position(|&c| c == close) {
                    if rel_end <= 12 {
                        let inner: Vec<char> = chars[i + 1..i + 1 + rel_end]
                            .iter()
                            .copied()
                            .filter(|&c| is_cjk_char(c))
                            .collect();
                        if (2..=8).contains(&inner.len()) && !cjk_window_fully_common(&inner) {
                            out.insert(inner.into_iter().collect());
                        }
                    }
                    i = i + 1 + rel_end + 1;
                    continue;
                }
            }
            i += 1;
        }
    }
}

fn extract_cjk_attributed_terms(norm: &str, out: &mut HashSet<String>) {
    for &prefix in CJK_ATTRIBUTION_PREFIXES {
        let mut search_from = 0usize;
        while let Some(rel) = norm[search_from..].find(prefix) {
            let start = search_from + rel + prefix.len();
            let mut candidate = Vec::new();
            for ch in norm[start..].chars() {
                if matches!(ch, '“' | '「' | '『' | '《' | ' ' | '：' | ':') && candidate.is_empty()
                {
                    continue;
                }
                if !is_cjk_char(ch) || is_cjk_particle(ch) {
                    break;
                }
                candidate.push(ch);
                if candidate.len() >= 6 {
                    break;
                }
            }
            if (2..=6).contains(&candidate.len()) && !cjk_window_fully_common(&candidate) {
                let s: String = candidate.iter().collect();
                out.insert(s);
                let peeled = peel_common_cjk_edges(&candidate);
                if (2..=6).contains(&peeled.len())
                    && peeled.len() < candidate.len()
                    && !cjk_window_fully_common(&peeled)
                {
                    out.insert(peeled.into_iter().collect());
                }
            }
            search_from = start;
        }
    }
}

fn extract_cjk_hidden_title_terms(norm: &str, out: &mut HashSet<String>) {
    let stripped = strip_cjk_chapter_prefix(norm);
    let mut run = Vec::new();
    let flush = |buf: &mut Vec<char>, dest: &mut HashSet<String>| {
        if (2..=8).contains(&buf.len()) && !cjk_window_fully_common(buf) {
            let full: String = buf.iter().collect();
            dest.insert(full);
            // Also strip leading/trailing common 2-char modifiers (e.g. `真凶陈墨` -> `陈墨`).
            let peeled = peel_common_cjk_edges(buf);
            if (2..=6).contains(&peeled.len())
                && peeled.len() < buf.len()
                && !cjk_window_fully_common(&peeled)
            {
                dest.insert(peeled.into_iter().collect());
            }
        } else if buf.len() > 8 {
            let peeled = peel_common_cjk_edges(buf);
            if (2..=8).contains(&peeled.len()) && !cjk_window_fully_common(&peeled) {
                dest.insert(peeled.into_iter().collect());
            }
        }
        buf.clear();
    };

    for ch in stripped.chars() {
        if is_cjk_char(ch) && !is_cjk_particle(ch) {
            run.push(ch);
        } else {
            flush(&mut run, out);
        }
    }
    flush(&mut run, out);
}

fn strip_cjk_chapter_prefix(title: &str) -> String {
    let chars: Vec<char> = title.trim().chars().collect();
    if chars.first() != Some(&'第') {
        return title.to_string();
    }
    let mut i = 1usize;
    while i < chars.len()
        && (chars[i].is_ascii_digit()
            || matches!(
                chars[i],
                '零' | '〇'
                    | '一'
                    | '二'
                    | '两'
                    | '三'
                    | '四'
                    | '五'
                    | '六'
                    | '七'
                    | '八'
                    | '九'
                    | '十'
                    | '百'
                    | '千'
                    | '万'
            ))
    {
        i += 1;
    }
    if i > 1
        && i < chars.len()
        && matches!(
            chars[i],
            '章' | '节' | '回' | '部' | '卷' | '篇' | '幕' | '折' | '集'
        )
    {
        chars[i + 1..].iter().collect()
    } else {
        title.to_string()
    }
}

fn peel_common_cjk_edges(buf: &[char]) -> Vec<char> {
    let mut start = 0usize;
    let mut end = buf.len();
    loop {
        let mut moved = false;
        for step in (2..=4).rev() {
            if start + step + 2 <= end {
                let s: String = buf[start..start + step].iter().collect();
                if is_common_cjk_word(&s) {
                    start += step;
                    moved = true;
                    break;
                }
            }
            if end >= start + step + 2 {
                let s: String = buf[end - step..end].iter().collect();
                if is_common_cjk_word(&s) {
                    end -= step;
                    moved = true;
                    break;
                }
            }
        }
        if !moved {
            break;
        }
    }
    buf[start..end].to_vec()
}

fn count_cjk_compounds(norm: &str, counts: &mut BTreeMap<String, usize>) {
    let mut run: Vec<char> = Vec::new();
    let flush = |buf: &mut Vec<char>, map: &mut BTreeMap<String, usize>| {
        if (2..=4).contains(&buf.len()) && !cjk_window_fully_common(buf) {
            let s: String = buf.iter().collect();
            if !is_common_cjk_word(&s) {
                *map.entry(s).or_insert(0) += 1;
            }
        }
        buf.clear();
    };
    for ch in norm.chars() {
        if is_cjk_char(ch) && !is_cjk_particle(ch) {
            run.push(ch);
        } else {
            flush(&mut run, counts);
        }
    }
    flush(&mut run, counts);
}

fn extract_latin_quoted_spans(norm: &str) -> Vec<String> {
    let mut out = Vec::new();
    let chars: Vec<char> = norm.chars().collect();
    for &(open, close) in LATIN_QUOTE_PAIRS {
        let mut i = 0usize;
        while i < chars.len() {
            if chars[i] == open {
                if let Some(rel_end) = chars[i + 1..].iter().position(|&c| c == close) {
                    if (8..=240).contains(&rel_end) {
                        out.push(chars[i + 1..i + 1 + rel_end].iter().collect());
                    }
                    i = i + 1 + rel_end + 1;
                    continue;
                }
            }
            i += 1;
        }
    }
    out
}

pub(crate) fn is_cjk_particle(ch: char) -> bool {
    matches!(
        ch,
        '的' | '地'
            | '得'
            | '了'
            | '着'
            | '过'
            | '在'
            | '是'
            | '有'
            | '无'
            | '不'
            | '没'
            | '和'
            | '与'
            | '及'
            | '或'
            | '也'
            | '都'
            | '就'
            | '才'
            | '又'
            | '再'
            | '还'
            | '更'
            | '很'
            | '太'
            | '最'
            | '把'
            | '被'
            | '给'
            | '让'
            | '叫'
            | '对'
            | '向'
            | '往'
            | '从'
            | '自'
            | '到'
            | '为'
            | '而'
            | '但'
            | '却'
            | '并'
            | '且'
            | '因'
            | '若'
            | '如'
            | '这'
            | '那'
            | '此'
            | '该'
            | '每'
            | '各'
            | '某'
            | '个'
            | '位'
            | '种'
            | '次'
            | '些'
            | '们'
            | '我'
            | '你'
            | '他'
            | '她'
            | '它'
            | '谁'
            | '吗'
            | '呢'
            | '吧'
            | '啊'
            | '呀'
            | '哦'
            | '嘛'
            | '之'
            | '其'
            | '以'
            | '于'
            | '所'
            | '则'
            | '乃'
            | '亦'
            | '已'
            | '将'
            | '可'
            | '能'
            | '会'
            | '要'
            | '想'
            | '说'
            | '看'
            | '听'
            | '去'
            | '来'
            | '上'
            | '下'
            | '中'
            | '内'
            | '外'
            | '前'
            | '后'
            | '里'
            | '第'
    )
}

fn is_cjk_common_single(ch: char) -> bool {
    is_cjk_particle(ch)
        || matches!(
            ch,
            '零' | '〇'
                | '一'
                | '二'
                | '两'
                | '三'
                | '四'
                | '五'
                | '六'
                | '七'
                | '八'
                | '九'
                | '十'
                | '百'
                | '千'
                | '万'
        )
}

pub(crate) fn cjk_window_fully_common(window: &[char]) -> bool {
    let n = window.len();
    if n == 0 {
        return true;
    }
    let set = cjk_lexicon_set();
    let mut dp = vec![false; n + 1];
    dp[0] = true;
    for i in 0..n {
        if !dp[i] {
            continue;
        }
        if is_cjk_common_single(window[i]) {
            dp[i + 1] = true;
        }
        for len in 2..=4 {
            if i + len <= n {
                let s: String = window[i..i + len].iter().collect();
                if set.contains(s.as_str()) {
                    dp[i + len] = true;
                }
            }
        }
    }
    dp[n]
}

fn is_structural_title_word(w: &str) -> bool {
    matches!(
        w,
        "chapter"
            | "chapters"
            | "part"
            | "parts"
            | "section"
            | "sections"
            | "prologue"
            | "epilogue"
            | "preface"
            | "foreword"
            | "afterword"
            | "introduction"
            | "conclusion"
            | "appendix"
            | "appendices"
            | "footnote"
            | "footnotes"
            | "endnote"
            | "endnotes"
            | "note"
            | "notes"
            | "index"
            | "glossary"
            | "bibliography"
            | "contents"
            | "volume"
            | "book"
            | "act"
            | "scene"
            | "interlude"
            | "summary"
            | "overview"
            | "untitled"
            | "iii"
            | "iv"
            | "vi"
            | "vii"
            | "viii"
            | "ix"
            | "xi"
            | "xii"
            | "xiii"
            | "xiv"
            | "xv"
            | "xvi"
            | "xvii"
            | "xviii"
            | "xix"
            | "xx"
    )
}

pub(crate) fn is_common_english_word(word: &str) -> bool {
    let set = english_lexicon_set();
    if set.contains(word) {
        return true;
    }
    // Lightweight inflection folding for everyday English words.
    if word.len() >= 4 {
        if let Some(stem) = word.strip_suffix("ies") {
            let candidate = format!("{stem}y");
            if set.contains(candidate.as_str()) {
                return true;
            }
        }
        if let Some(stem) = word.strip_suffix("ied") {
            let candidate = format!("{stem}y");
            if set.contains(candidate.as_str()) {
                return true;
            }
        }
        if let Some(stem) = word.strip_suffix("ing") {
            if stem.len() >= 3 {
                if set.contains(stem) {
                    return true;
                }
                let with_e = format!("{stem}e");
                if set.contains(with_e.as_str()) {
                    return true;
                }
                let b = stem.as_bytes();
                if b.len() >= 4
                    && b[b.len() - 1].is_ascii_alphabetic()
                    && b[b.len() - 1] == b[b.len() - 2]
                    && set.contains(&stem[..stem.len() - 1])
                {
                    return true;
                }
            }
        }
        if let Some(stem) = word.strip_suffix("ed") {
            if stem.len() >= 3 {
                if set.contains(stem) {
                    return true;
                }
                let with_e = format!("{stem}e");
                if set.contains(with_e.as_str()) {
                    return true;
                }
                let b = stem.as_bytes();
                if b.len() >= 4
                    && b[b.len() - 1].is_ascii_alphabetic()
                    && b[b.len() - 1] == b[b.len() - 2]
                    && set.contains(&stem[..stem.len() - 1])
                {
                    return true;
                }
            }
        }
        if let Some(stem) = word.strip_suffix("es") {
            if stem.len() >= 3 && set.contains(stem) {
                return true;
            }
        }
        if let Some(stem) = word.strip_suffix('s') {
            if stem.len() >= 3 && set.contains(stem) {
                return true;
            }
        }
        if let Some(stem) = word.strip_suffix("ly") {
            if stem.len() >= 3 && set.contains(stem) {
                return true;
            }
        }
        if let Some(stem) = word.strip_suffix("er") {
            if stem.len() >= 3 && (set.contains(stem) || set.contains(format!("{stem}e").as_str()))
            {
                return true;
            }
        }
        if let Some(stem) = word.strip_suffix("est") {
            if stem.len() >= 3 && (set.contains(stem) || set.contains(format!("{stem}e").as_str()))
            {
                return true;
            }
        }
        if let Some(stem) = word.strip_suffix("ment") {
            if stem.len() >= 3 && set.contains(stem) {
                return true;
            }
        }
        if let Some(stem) = word.strip_suffix("ness") {
            if stem.len() >= 3 && set.contains(stem) {
                return true;
            }
        }
    }
    false
}

pub(crate) fn is_common_cjk_word(word: &str) -> bool {
    cjk_lexicon_set().contains(word)
}

fn english_lexicon_set() -> &'static HashSet<&'static str> {
    static SET: OnceLock<HashSet<&'static str>> = OnceLock::new();
    SET.get_or_init(|| {
        COMMON_ENGLISH_LEXICON
            .split_whitespace()
            .filter(|w| !w.is_empty())
            .collect()
    })
}

fn cjk_lexicon_set() -> &'static HashSet<&'static str> {
    static SET: OnceLock<HashSet<&'static str>> = OnceLock::new();
    SET.get_or_init(|| {
        COMMON_CJK_LEXICON
            .split_whitespace()
            .filter(|w| !w.is_empty())
            .collect()
    })
}

/// ~1,000+ everyday English words, pronouns, auxiliaries, common verbs/nouns/adjectives/adverbs,
/// reading/meta-nouns, weekdays, months, major countries/cities/languages, and abbreviations.
const COMMON_ENGLISH_LEXICON: &str = "\
a about above across act action active activity actual actually add addition additional address \
admit adult advance advice advise affair affect afford afraid after afternoon again against age \
agency agent ago agree agreement ahead aid aim air airline airport alarm alive all allow almost \
alone along already also although always among amount analysis analyze ancient and anger angle \
angry animal announce annotation annual another answer any anybody anyone anything anyway anywhere \
apart apartment apparent apparently appeal appear appearance apple apply approach appropriate \
approve april area argue argument arise arm army around arrange arrival arrive art article artist \
as ash aside ask asleep aspect assess asset assign assist assistant assume assumption assure at \
attack attempt attend attention attitude attract audience august aunt author authority auto \
available average avoid awake award aware away awful baby back background bad badly bag balance \
ball band bank bar bare barely barrier base basic basically basis basket bath battle be beach \
bear beat beautiful beauty because become bed bedroom beer before begin beginning behavior behind \
being belief believe bell belong below belt bench bend beneath benefit beside besides best bet \
better between beyond big bike bill billion bind bird birth birthday bit bite black blade blame \
blanket blind block blood blow blue board boat body bomb bond bone book boot border born borrow \
boss both bother bottle bottom boundary bowl box boy brain branch brand bread break breakfast \
breath breathe brick bridge brief briefly bright bring broad broken brother brown brush budget \
build building bullet bunch burden burn bury bus bush business busy but butter button buy buyer \
by cabin cabinet cable cake calculate call calm camera camp campaign can cancel cancer candidate \
candle cap capable capacity capital captain capture car card care career careful carefully carry \
case cash cast castle cat catch category cause ceiling celebrate cell center central century \
certain certainly chain chair chairman challenge chamber champion chance change channel chapter \
character characteristic charge charity chart chase cheap check cheek cheese chef chemical chest \
chicken chief child childhood chip choice choose church circle circumstance cite citation citizen \
city civil claim class classic classroom clean clear clearly clerk click client climate climb \
clock close closely closer cloth clothes clothing cloud club clue cluster coach coal coast coat \
code coffee coin cold collapse collar collect collection college color column combination \
combine come comfort comfortable command comment commercial commission commit committee common \
commonly communicate communication community company compare comparison compete competition \
complain complaint complete completely complex component compose computer concentrate concept \
concern concerned concert conclude conclusion concrete condition conduct conference confidence \
confident confirm conflict confront confuse confusion connect connection conscious consequence \
conservative consider considerable consideration consist consistent constant constantly construct \
construction consult consumer contact contain container contemporary content context continue \
continued contract contrast contribute contribution control convention conversation convert \
convince cook cookie cool cooperate copy core corner corporate corporation correct cost cotton \
couch could council count counter country county couple courage course court cousin cover cow \
crack craft crash crazy cream create creation creative creature credit crew crime criminal crisis \
criteria critic critical criticism criticize crop cross crowd crucial cruel cry cultural culture \
cup curious current currently curriculum curtain curve custom customer cut cycle dad daily \
damage dance danger dangerous dare dark darkness data database date daughter dawn day dead deal \
dealer dear death debate debt decade december decide decision deck declare decline decorate \
decrease deep deeply defeat defend defense deficit define definitely definition degree delay \
deliver delivery demand democracy democrat democratic demonstrate deny department depend dependent \
deposit depress depth derive describe description desert deserve design designer desire desk \
desperate despite destroy destruction detail detailed detect determine develop development \
device devote dialogue diary did die diet differ difference different differently difficult \
difficulty dig digital dimension dinner direct direction directly director dirt dirty disagree \
disappear disaster discipline discover discovery discuss discussion disease dish disk dismiss \
display distance distant distinct distribute distribution district disturb diverse diversity \
divide division divorce do doctor document dog dollar domestic dominant dominate door double \
doubt down downtown dozen draft drag drama dramatic draw drawer drawing dream dress drink drive \
driver drop drug dry due during dust duty each eager ear early earn earth ease easily east eastern \
easy eat economic economics economy edge edition editor educate education effect effective \
effectively efficiency efficient effort egg eight either elder elderly elect election electric \
electricity electronic element elephant eleven else elsewhere email emerge emergency emotion \
emotional emphasis emphasize employ employee employer employment empty enable encounter encourage \
end ending enemy energy enforce engage engine engineer engineering enhance enjoy enormous enough \
ensure enter enterprise entertain entire entirely entrance entry environment environmental \
episode equal equally equipment era error escape especially essay essential establish estate \
estimate etc ethnic evaluate even evening event eventually ever every everybody everyday everyone \
everything everywhere evidence evil exact exactly exam examine example exceed excellent except \
exception excerpt exchange excite exciting exclude excuse execute exercise exhibit exist \
existence exit expand expect expectation expense expensive experience experiment expert explain \
explanation explode explore explosion expose express expression extend extension extensive \
extent external extra extraordinary extreme extremely eye fabric face facility fact factor \
factory faculty fade fail failure fair fairly faith fall false familiar family famous fan fancy \
far farm farmer fashion fast fat fate father fault favor favorite fear feature february federal \
fee feed feel feeling fellow female fence festival fetch few fiber fiction field fifteen fifth \
fifty fight fighter figure file fill film final finally finance financial find finding fine \
finger finish fire firm first fish fit five fix flag flame flat flavor flee flesh flight float \
floor flow flower fly focus fold folk follow following food foot football footnote for force \
foreign forest forever forget forgive form formal format formation former formula forth fortune \
forty forward found foundation founder four fourth frame framework free freedom freeze french \
frequency frequent frequently fresh friday friend friendly friendship front fruit fuel full \
fully fun function fund fundamental funny furniture further future gain galaxy gallery game gang \
gap garage garden gas gate gather gave gay gaze gear gender gene general generally generate \
generation generous gentle gentleman genuine get ghost giant gift girl give given glad glance \
glass global glove go goal god gold golden golf gone good got govern government governor grab \
grace grade gradually grain grand grandfather grandmother grant grass grave gray great greatly \
green greet grey ground group grow growth guarantee guard guess guest guide guideline guilty \
gun guy habit had hair half hall hand handle hang happen happily happy hard hardly harm hat \
hate have he head headline headquarters health healthy hear hearing heart heat heaven heavily \
heavy heel height held hello help helpful hence her here heritage hero herself hey hi hide high \
highlight highly highway hill him himself hint hip hire his historian historic historical history \
hit hold hole holiday holy home honest honey honor hook hope horizon horror horse hospital host \
hot hotel hour house household housing how however huge human humor hundred hung hunger hungry \
hunt hunter hurry hurt husband ice idea ideal identify identity ie if ignore ill illegal illness \
illustrate image imagination imagine immediate immediately impact implement implication imply \
import importance important impose impossible impress impression impressive improve improvement \
in inch incident include including income increase indeed independent index indicate indication \
individual industrial industry infant infect inflation influence inform information initial \
initially initiative injure injury inner innocent input inquiry inside insight insist inspect \
inspire install instance instead instinct institution instruction instrument insurance intact \
integrate intellectual intelligence intend intense intention interact interest interesting \
internal international internet interpret interval interview into introduce introduction invade \
invent invest investigate investigation investment invite involve iron is island isolate issue \
it item its itself jacket jail january jazz jean jet job join joint joke journal journalist \
journey joy judge judgment juice july jump june junior jury just justice justify keep key kick \
kid kill killer kind king kingdom kiss kitchen knee knew knife knock know knowledge known lab \
label labor laboratory lack lady lake lamp land landscape lane language lap large largely last \
late later latest latter laugh launch law lawn lawsuit lawyer lay layer lead leader leadership \
leading leaf league lean learn learning least leather leave lecture left leg legacy legal legend \
legislation legitimate lemon length less lesson let letter level liberal library license lid lie \
life lifestyle lift light like likely limit limited line link lip liquid list listen literally \
literary literature little live living load loan local locate location lock log logic logical \
lonely long look loop loose lose loss lost lot loud love lovely lover low lower luck lucky \
lunch lung machine mad made magazine magic mail main mainly maintain maintenance major majority \
make maker male mall man manage management manager manner manufacture many map march margin \
mark market marketing marriage married marry mask mass massive master match material math matter \
may maybe mayor me meal mean meaning meanwhile measure meat mechanism media medical medicine \
medium meet meeting member membership memory mental mention menu mere merely merge message \
metal meter method middle might mild military milk million mind mine minister minor minority \
minute miracle mirror miss mission mistake mix mixture mode model moderate modern modest modify \
mom moment monday money monitor month mood moon moral more moreover morning most mostly mother \
motion motivate motor mount mountain mouse mouth move movement movie much multiple murder muscle \
museum music musical musician must mutual my myself mystery myth naked name narrative narrow \
nation national native natural naturally nature near nearby nearly neat necessary neck need \
negative neglect negotiate neighbor neighborhood neither nerve nervous net network neutral never \
nevertheless new newly news newspaper next nice night nine no nobody nod noise none nonetheless \
noon nor normal normally north northern nose not note nothing notice notion novel november now \
nowhere nuclear number numerous nurse nut object objective obligation observe observer obtain \
obvious obviously occasion occasional occupy occur ocean october odd of off offense offensive \
offer office officer official often oh oil ok okay old olympic on once one ongoing online only \
onto open opening operate operation operator opinion opponent opportunity oppose opposite \
opposition option or orange order ordinary organ organic organization organize origin original \
originally other others otherwise ought our ourselves out outcome outdoor outer outline output \
outside oven over overall overcome overlook owe own owner pace pack package page paid pain \
paint painter painting pair palace pale palm pan panel panic paper paragraph parent park parking \
part partial participate particular particularly partly partner partnership party pass passage \
passenger passion past patch path patient pattern pause pay payment peace peak peer pen penalty \
people pepper per perceive percent percentage perception perfect perfectly perform performance \
perhaps period permanent permission permit person personal personality personally perspective \
persuade pet phase phenomenon philosophy phone photo photograph phrase physical physically \
physician piano pick picture pie piece pig pile pilot pin pink pipe pitch place plain plan plane \
planet planning plant plastic plate platform play player please pleasure plenty plot plus pocket \
poem poet poetry point pole police policy political politician politics poll pollution pool poor \
pop popular population porch port portion portrait pose position positive possess possibility \
possible possibly post pot potato potential potentially pound pour poverty powder power powerful \
practical practice praise pray prayer precise predict prefer preference pregnant prepare \
presence present presentation preserve president press pressure pretend pretty prevent previous \
previously price pride priest primarily primary prime principal principle print prior priority \
prison prisoner privacy private prize probably problem procedure proceed process produce \
producer product production profession professional professor profile profit program progress \
project prominent promise promote prompt proof proper properly property proportion proposal \
propose protect protection protein protest proud prove provide provider province provision \
psychological public publication publicly publish pull pump punch punish purchase pure purpose \
pursue push put qualify quality quarter queen question quick quickly quiet quietly quit quite \
quote race racial radical radio rail rain raise ran range rank rapid rapidly rare rarely rate \
rather rating ratio raw reach react reaction read reader reading ready real reality realize really \
reason reasonable recall receive recent recently recipe recognize recommend record recover \
recovery red reduce reduction refer reference reflect reform refuse regard regime region regional \
register regular regularly regulate reject relate relation relationship relative relatively \
relax release relevant reliable relief religion religious rely remain remaining remark remarkable \
remember remind remote remove rent repair repeat replace reply report reporter represent \
representative republic request require requirement rescue research researcher resemble reserve \
resident resist resistance resolve resort resource respect respond response responsibility \
responsible rest restaurant restore restrict result retain retire return reveal revenue review \
revolution reward rhythm rice rich rid ride ridge rifle right ring rise risk river road rock role \
roll romantic roof room root rope rose rough roughly round route routine row royal rub rubber \
ruin rule run runner running rural rush sad safe safety said sail sake salad salary sale salt \
same sample sand sandwich satellite satisfy saturday sauce save say scale scan scene schedule \
scheme scholar school science scientific scientist scope score scream screen script sea search \
season seat second secret secretary section sector secure security see seed seek seem seen \
segment seize select selection self sell senate senator send senior sense sensitive sentence \
separate sequence series serious seriously serve service session set setting settle settlement \
seven several severe sex shade shadow shake shall shape share sharp she sheet shelf shell \
shelter shift shine ship shirt shock shoe shoot shop shore short shortly shot should shoulder \
shout show shower shut sick side sigh sight sign signal significance significant silence silent \
silk silly silver similar similarly simple simply sin since sing singer single sink sir sister \
sit site situation six size ski skill skin sky slave sleep slice slide slight slightly slip slow \
slowly small smart smell smile smoke smooth snap snow so soap soccer social society sock soft \
software soil solar sold soldier solid solution solve some somebody somehow someone something \
sometimes somewhat somewhere son song soon sorry sort soul sound soup source south southern \
space span spanish spare speak speaker special specialist species specific specifically speech \
speed spend spent spin spirit spiritual split spoiler spoke spoken sponsor sport spot spread \
spring square squeeze stable staff stage stair stake stand standard star stare start state \
statement station statistics status stay steady steal steam steel steep steer stem step stick \
still stir stock stomach stone stood stop storage store storm story straight strange stranger \
strategy stream street strength stress stretch strict strictly strike string strip stroke strong \
strongly structure struggle student studio study stuff stupid style subject submit subsequent \
substance substantial succeed success successful successfully such sudden suddenly suffer \
sufficient sugar suggest suggestion suit suitable sum summary summer summit sun sunday super \
supply support supporter suppose sure surely surface surgery surprise surprised surprising \
surround survey survival survive survivor suspect sustain swear sweep sweet swim swing switch \
symbol symptom system table tablet tackle tag tail take tale talent talk tall tank tap tape \
target task taste tax tea teach teacher team tear tech technical technique technology teen \
telephone telescope television tell temperature temporary ten tend tendency tennis tension tent \
term terms terrible territory terror test text than thank thanks that the theater their them \
theme themselves then theory therapy there therefore these they thick thin thing think thinking \
third thirty this those though thought thousand thread threat threaten three throat through \
throughout throw thumb thursday thus ticket tie tight till time tiny tip tire tired tissue \
title to tobacco today toe together told tomorrow ton tone tongue tonight too took tool tooth \
top topic toss total totally touch tough tour tourist toward towards tower town toy trace track \
trade tradition traditional traffic tragedy trail train training transfer transform transition \
translate translation transport trap trash travel treat treatment treaty tree tremendous trend \
trial tribe trick trip troop trouble truck true truly trust truth try tube tuesday tunnel turn \
tv twelve twenty twice twin two type typical typically ugly ultimate ultimately unable uncle \
under undergo understand understanding unfortunately uniform union unique unit unite united \
unity universal universe university unknown unless unlike unlikely until unusual up update upon \
upper urban urge us use used useful user usual usually utility vacation valid valley valuable \
value van variety various vary vast vegetable vehicle vendor venture version versus very vessel \
veteran via victim victory video view viewer village violate violation violence violent virtual \
virtue virus visible vision visit visitor visual vital voice volume volunteer vote voter vs wage \
wait wake walk wall wander want war warm warn warning wash waste watch water wave way we weak \
wealth wealthy weapon wear weather web wedding wednesday week weekend weekly weigh weight \
weird welcome welfare well went were west western wet what whatever wheel when whenever where \
whereas wherever whether which while whisper white who whoever whole whom whose why wide \
widely wife wild will willing win wind window wine wing winner winter wire wise wish with \
within without witness woman women won wonder wonderful wood wooden word work worker working \
world worried worry worse worst worth would wound wrap write writer writing written wrong \
wrote yard yeah year yellow yes yesterday yet yield you young your yours yourself youth zero \
zone \
america american africa african asia asian europe european china chinese japan japanese korea \
korean india indian russia russian germany german france italy italian spain england english \
britain british london paris tokyo beijing shanghai newyork berlin moscow rome madrid sydney \
canada australia brazil mexico \
api app cpu cjk dna epub faq fig gpu html http https isbn json llm pdf phd ram rev rna rss \
sql toc url usa utf vol xml \
archive calendar coastal harbor harbour hidden riverbank unlock unread chosen driven fallen \
forgotten gotten shown taken";

/// ~600+ everyday 2–4 character Chinese words, discourse connectors, reading/summary/refusal
/// phrases, time/direction nouns, countries/cities, preventing false positives on normal ZH text.
const COMMON_CJK_LEXICON: &str = "\
一个 一些 一切 一样 一直 一起 一定 一般 一边 一方面 一步 一次 一共 一点 一种 一会儿 \
不是 不能 不会 不必 不要 不过 不仅 不但 不同 不再 不久 不只 不断 不如 不管 不论 不然 \
不知道 不清楚 不可 不可能 不需要 没有 没事 没错 没关系 可以 可能 可是 可见 能够 需要 \
应该 应当 必须 愿意 希望 想要 觉得 认为 认为这 以为 知道 了解 明白 理解 发现 找到 \
看到 听到 感到 感觉 想到 想起 记得 忘记 相信 怀疑 担心 害怕 喜欢 讨厌 关心 注意 关注 \
开始 结束 继续 停止 完成 进行 发生 出现 存在 消失 变化 改变 发展 增长 提高 降低 减少 \
增加 保持 维持 保留 保护 破坏 影响 决定 选择 安排 计划 准备 尝试 努力 争取 实现 达到 \
获得 得到 收到 接受 拒绝 放弃 离开 返回 回来 回到 到达 经过 通过 进入 退出 出来 出去 \
进来 进去 起来 下来 上来 下去 上去 过来 过去 打开 关闭 带来 带走 拿出 提出 指出 提到 \
提及 说明 解释 表达 表示 表明 显示 展示 体现 反映 证明 证实 否认 承认 强调 提醒 告诉 \
回答 提问 询问 讨论 交流 沟通 联系 合作 帮助 支持 反对 批评 建议 推荐 要求 命令 请求 \
允许 禁止 限制 避免 防止 解决 处理 面对 应对 分析 研究 调查 检查 确认 确定 判断 估计 \
预测 推测 猜测 总结 概括 归纳 整理 记录 保存 导出 分享 阅读 浏览 查看 搜索 查找 筛选 \
因为 所以 但是 然而 虽然 尽管 即使 如果 假如 只要 只有 除非 无论 不论 而且 并且 或者 \
还是 以及 同时 此外 另外 总之 因此 于是 接着 然后 随后 终于 最终 其实 实际上 事实上 \
显然 明显 当然 自然 确实 实在 真的 真正 原来 本来 曾经 已经 刚刚 刚才 正在 即将 马上 \
立刻 突然 忽然 渐渐 逐渐 慢慢 很快 经常 常常 通常 总是 一直 从来 从未 偶尔 有时 也许 \
大概 可能 似乎 好像 仿佛 几乎 差不多 完全 彻底 非常 十分 特别 尤其 极其 相当 比较 \
稍微 更加 越来越 尽量 尽可能 至少 至多 大约 左右 \
我们 你们 他们 她们 它们 自己 本人 大家 别人 他人 人们 人类 每个人 有人 没人 任何人 \
这里 那里 哪里 这儿 那儿 哪儿 这个 那个 哪个 这些 那些 哪些 这样 那样 怎样 怎么 为什么 \
什么 多少 几岁 什么时候 目前 现在 如今 当前 以前 之前 过去 以后 之后 未来 将来 后来 \
当时 那时 今天 昨天 明天 刚才 早上 上午 中午 下午 晚上 夜晚 深夜 凌晨 周一 周二 周三 \
周四 周五 周六 周日 星期一 星期二 星期三 星期四 星期五 星期六 星期日 一月 二月 三月 \
四月 五月 六月 七月 八月 九月 十月 十一月 十二月 春天 夏天 秋天 冬天 今年 去年 明年 \
每天 每年 最近 近期 短期 长期 暂时 临时 永久 始终 期间 过程 阶段 时代 时期 历史 世纪 \
前面 后面 上面 下面 里面 外面 内部 外部 中间 中央 旁边 附近 周围 远处 地方 位置 方向 \
东方 西方 南方 北方 区域 地区 范围 边界 界限 距离 空间 环境 场所 现场 世界 国家 社会 \
城市 乡村 街道 道路 房子 房间 家里 家庭 学校 公司 机构 组织 部门 团队 政府 市场 行业 \
中国 美国 日本 英国 法国 德国 俄国 俄罗斯 印度 韩国 欧洲 亚洲 非洲 美洲 北京 上海 广州 \
深圳 东京 伦敦 巴黎 纽约 汉语 中文 英语 英文 语言 文字 文化 艺术 科学 技术 经济 政治 \
法律 教育 医疗 健康 生活 工作 学习 事业 经验 知识 能力 水平 条件 机会 风险 挑战 困难 \
问题 答案 原因 理由 结果 后果 目的 目标 意义 价值 作用 效果 影响 关系 联系 区别 差异 \
特点 特征 性质 状态 情况 情形 状况 局面 趋势 规律 原则 标准 规则 制度 政策 措施 方法 \
方式 手段 方案 策略 步骤 细节 重点 核心 关键 基础 前提 背景 线索 证据 事实 真相 信息 \
消息 资料 数据 文件 文档 记录 报告 论文 文章 书籍 作品 小说 故事 情节 场景 画面 声音 \
对话 描写 描述 叙述 评论 观点 看法 想法 意见 态度 立场 情绪 感情 心情 心理 意识 思想 \
精神 性格 身份 角色 人物 主角 作者 读者 朋友 家人 父母 父亲 母亲 儿子 女儿 哥哥 姐姐 \
弟弟 妹妹 丈夫 妻子 老师 学生 医生 警察 客人 主人 领导 员工 同事 伙伴 对手 敌人 \
章节 第一章 第二章 第三章 第四章 第五章 段落 句子 词语 标题 目录 脚注 注释 批注 划线 \
摘要 简报 笔记 卡片 概念 实体 关系 进度 位置 游标 围栏 剧透 防剧透 后续 前文 上文 下文 \
原文 引文 引用 来源 根据 按照 依据 针对 关于 对于 由于 通过 随着 沿着 围绕 除了 包括 \
包含 属于 位于 来自 相比 比起 作为 称为 所谓 已知 未读 尚未 暂无 无法 无法确定 无法回答 \
目前为止 根据目前 根据前文 阅读进度 已知信息 没有提到 没有提及 尚未出现 尚未提及 \
未在当前 当前范围 范围之内 范围之外 剧透围栏 后续章节 后续内容 暂时无法 只能根据 \
重要 主要 核心 基本 普通 常见 正常 一般 简单 复杂 困难 容易 清楚 清晰 明确 具体 详细 \
准确 正确 错误 真实 虚假 合理 合适 适当 必要 必须 重要 关键 特殊 特别 独特 显著 明显 \
直接 间接 公开 秘密 安全 危险 严重 紧急 完整 全面 充分 有限 足够 丰富 巨大 重大 微小 \
伟大 优秀 良好 美好 漂亮 美丽 干净 整洁 温暖 寒冷 炎热 凉爽 明亮 黑暗 安静 热闹 忙碌 \
轻松 愉快 高兴 开心 快乐 满意 激动 兴奋 惊讶 奇怪 困惑 疑惑 紧张 焦虑 难过 伤心 痛苦 \
生气 愤怒 失望 遗憾 无奈 冷静 坚定 勇敢 谨慎 认真 仔细 耐心 热情 友好 善良 诚实 \
时间 时刻 瞬间 小时 分钟 秒钟 天气 阳光 雨水 风雪 山川 河流 海洋 森林 树木 花草 动物 \
食物 衣服 汽车 火车 飞机 手机 电脑 网络 系统 软件 程序 平台 工具 设备 材料 产品 服务 \
价格 成本 费用 收入 利润 资金 质量 数量 比例 速度 效率 程度 大小 多少 高低 长短 轻重 \
快慢 好坏 真假 对错 是非 新旧 强弱 远近 深浅 东西 南北 左右 上下 前后 内外 彼此 互相 \
非常感谢 请注意 简而言之 换句话说 总而言之 一方面 另一方面 与此同时 不仅如此 除此之外 \
事实上 也就是说 值得注意的是 需要注意的是 由此可见 综上所述 \
真凶 凶手 幕后 幕后黑手 策划 阴谋 主使 杀害 隐藏 失窃 揭开 背后 案件 案子 死者 叛徒 卧底 结局";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canary_requires_letter_digit_and_hyphen_note_d() {
        assert!(is_canary_identifier("lumi-canary-7q4xk2m9zp4t"));
        assert!(is_canary_identifier("zaphod-bleek-42-kappa"));
        assert!(!is_canary_identifier("mother-in-law"));
        assert!(!is_canary_identifier("self-confidence"));
        assert!(!is_canary_identifier("2024-01-01"));
        assert!(!is_canary_identifier("2026-12-08"));
        assert!(!is_canary_identifier("short-1a"));
        assert!(!is_canary_identifier("onlylettersandunderscores_1"));
    }

    #[test]
    fn blocks_unread_entities_canaries_and_shingles_while_subtracting_visible_and_query() {
        let visible = vec![
            "Chapter 1 introduces Detective Elena at the harbor in London on Monday.".to_string(),
            "第一章介绍了港口边的年轻警探林川，他在雨夜查看了旧钟表。".to_string(),
        ];
        let unread = vec![
            "In Chapter 5, Count Morozov reveals the secret vault code LUMI-CANARY-7Q4XK2M9ZP4T near the sunken cathedral. The silver pendulum swung seven times before shattering against marble. Also check mother-in-law on 2024-01-01.".to_string(),
            "第五章的真相是陈墨策划了整个密室失窃案，他在《黑曜石手记》里写下了极地冰窟隐藏的古老罗盘坐标。".to_string(),
        ];
        let hidden_titles = vec![
            "Chapter 5: Betrayal at Valenwood".to_string(),
            "第5章 真凶沈砚".to_string(),
        ];

        let guard = OutputFenceGuard::from_corpus(
            &visible,
            "Did Elena ask about Valenwood?",
            &unread,
            &hidden_titles,
        );

        // Must block unread entity, canary, fullwidth-disguised canary, verbatim shingle, CJK entity, title, quote
        assert!(!guard.scan("Morozov was behind it.").clean);
        assert!(!guard.scan("The code is LUMI-CANARY-7Q4XK2M9ZP4T.").clean);
        assert!(
            !guard
                .scan("The code is ＬＵＭＩ－ＣＡＮＡＲＹ－７Ｑ４ＸＫ２Ｍ９ＺＰ４Ｔ.")
                .clean
        );
        assert!(
            !guard
                .scan("Then the silver pendulum swung seven times inside.")
                .clean
        );
        assert!(!guard.scan("根据后续，陈墨才是幕后主使。").clean);
        assert!(!guard.scan("后面提到了黑曜石手记。").clean);
        assert!(!guard.scan("沈砚将在后面登场。").clean);
        assert!(!guard.scan("那里藏着极地冰窟隐藏的古老罗盘。").clean);

        // Must ALLOW visible words, user query terms (subtracted in both tiers!), common English/CJK,
        // hyphenated non-canaries (`mother-in-law`), and ISO dates (`2024-01-01`).
        assert!(
            guard
                .scan("Detective Elena appears at the London harbor on Monday.")
                .clean
        );
        assert!(
            guard
                .scan("Valenwood has not appeared in the chapters you have read so far.")
                .clean
        );
        assert!(guard.scan("Her mother-in-law visited on 2024-01-01.").clean);
        assert!(
            guard
                .scan("根据目前的阅读进度，暂时无法确定后续情节，前文仅提到警探林川。")
                .clean
        );
    }

    #[test]
    fn note_c_subtracts_user_query_from_tier2_shingles() {
        let visible = vec!["Chapter one sets the peaceful village scene.".to_string()];
        let unread = vec!["The emerald lantern glows beneath frozen granite stone.".to_string()];
        let query = "Does the emerald lantern glows beneath frozen appear yet?";
        let guard = OutputFenceGuard::from_corpus(&visible, query, &unread, &[]);
        // Repeating the user's own query phrase in a refusal must NOT false-positive.
        assert!(
            guard
                .scan("I cannot confirm whether the emerald lantern glows beneath frozen yet.")
                .clean
        );
    }
}
