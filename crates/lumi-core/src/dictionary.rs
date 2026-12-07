//! Offline dictionary engine: plaintext-only definitions, morphological lemma fallback,
//! a built-in core dictionary, and a TSV / CSV / JSON corpus importer.
//!
//! Everything in this module is defensive by design:
//! - Every stored string passes through [`strip_html_to_plain_definition`], so StarDict
//!   corpora that embed `<br>`, `<b>`, `<font>` or `<script>` can never inject markup into
//!   the reader UI (definitions are pure plaintext, zero XSS surface).
//! - Imports are bounded by [`MAX_DICTIONARY_IMPORT_BYTES`] and [`MAX_DICTIONARY_IMPORT_ROWS`]
//!   and are written in one `BEGIN IMMEDIATE` transaction.
//! - Lookup is pure SQL + a pure built-in fallback, so inline word lookup works fully offline
//!   even before an external ECDICT / StarDict corpus is imported.

use rusqlite::{params, OptionalExtension};

use crate::db::user::UserStore;
use crate::error::{ErrorCode, LumiError, LumiResult};
use crate::models::{
    DictionaryEntry, DictionaryLookupResponse, ImportDictionaryRequest, ImportDictionaryResponse,
};

/// Hard cap for one sanitized definition / translation field (characters, not bytes).
pub const MAX_DEFINITION_CHARS: usize = 2048;
/// Hard cap for one sanitized headword (characters).
pub const MAX_WORD_CHARS: usize = 128;
/// Hard cap for one sanitized phonetic transcription (characters).
pub const MAX_PHONETIC_CHARS: usize = 128;
/// Hard cap for one sanitized part-of-speech tag (characters).
pub const MAX_POS_CHARS: usize = 64;
/// Hard cap for one sanitized exchange / inflection descriptor (characters).
pub const MAX_EXCHANGE_CHARS: usize = 512;
/// Maximum accepted import payload (32 MiB).
pub const MAX_DICTIONARY_IMPORT_BYTES: usize = 32 * 1024 * 1024;
/// Maximum accepted rows per import batch.
pub const MAX_DICTIONARY_IMPORT_ROWS: usize = 200_000;
/// Maximum number of prefix suggestions returned by [`lookup_word`].
pub const MAX_SUGGESTIONS: usize = 20;

const MAX_TAG_SCAN_BYTES: usize = 512;
const MAX_SCANNED_OUTPUT_CHARS: usize = MAX_DEFINITION_CHARS * 4;

// ---------------------------------------------------------------------------
// 1. Pure-plaintext sanitizer
// ---------------------------------------------------------------------------

/// Strip every HTML/XML construct out of a raw dictionary definition.
///
/// `<script>` / `<style>` bodies are dropped entirely, `<br>` becomes a newline, every other
/// tag collapses to a single space, control characters are removed, runs of whitespace are
/// collapsed, and the result is capped at [`MAX_DEFINITION_CHARS`] characters.
pub fn strip_html_to_plain_definition(raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }

    let bytes = raw.as_bytes();
    let mut out = PlainText::default();
    let mut i = 0usize;

    while i < bytes.len() {
        if out.chars >= MAX_SCANNED_OUTPUT_CHARS {
            break;
        }

        let tag = if bytes[i] == b'<' {
            scan_tag(raw, i)
        } else {
            None
        };
        if let Some(tag) = tag {
            match tag.name.as_str() {
                "script" | "style" => {
                    let resume = find_closing_tag(bytes, tag.end, &tag.name).unwrap_or(bytes.len());
                    i = resume;
                    out.space();
                    continue;
                }
                "br" => out.newline(),
                "" => {}
                _ => out.space(),
            }
            i = tag.end;
            continue;
        }

        let ch = match raw[i..].chars().next() {
            Some(ch) => ch,
            None => break,
        };
        i += ch.len_utf8();

        if ch.is_control() {
            match ch {
                '\n' | '\r' | '\u{0b}' | '\u{0c}' => out.newline(),
                '\t' => out.space(),
                _ => {}
            }
            continue;
        }
        if ch.is_whitespace() {
            out.space();
            continue;
        }
        out.push(ch);
    }

    out.finish()
}

#[derive(Default)]
struct PlainText {
    text: String,
    chars: usize,
}

impl PlainText {
    fn push(&mut self, ch: char) {
        self.text.push(ch);
        self.chars = self.chars.saturating_add(1);
    }

    fn space(&mut self) {
        if self.text.is_empty() {
            return;
        }
        if !self.text.ends_with(' ') && !self.text.ends_with('\n') {
            self.push(' ');
        }
    }

    fn newline(&mut self) {
        while self.text.ends_with(' ') {
            self.text.pop();
        }
        if self.text.is_empty() || self.text.ends_with('\n') {
            return;
        }
        self.push('\n');
    }

    fn finish(mut self) -> String {
        if self.chars > MAX_DEFINITION_CHARS {
            self.text = self.text.chars().take(MAX_DEFINITION_CHARS).collect();
        }
        self.text.trim().to_string()
    }
}

struct ScannedTag {
    name: String,
    end: usize,
}

/// Recognize a well-formed-looking tag starting at `start` (which must be a `<`).
///
/// Returns `None` for a stray `<` in prose (e.g. `5 < 6`), which is then kept verbatim.
fn scan_tag(raw: &str, start: usize) -> Option<ScannedTag> {
    let rest = raw.get(start..)?;
    let mut name = String::new();
    let mut name_done = false;
    let mut end = None;

    for (offset, ch) in rest.char_indices().skip(1) {
        if offset > MAX_TAG_SCAN_BYTES {
            return None;
        }
        if ch == '>' {
            end = Some(start + offset + ch.len_utf8());
            break;
        }
        if ch == '<' {
            return None;
        }
        if name_done {
            continue;
        }
        if ch.is_ascii_alphanumeric() {
            name.push(ch.to_ascii_lowercase());
            continue;
        }
        if name.is_empty() && matches!(ch, '/' | '!' | '?') {
            continue;
        }
        if ch.is_whitespace() {
            if !name.is_empty() {
                name_done = true;
            }
            continue;
        }
        name_done = true;
    }

    end.map(|end| ScannedTag { name, end })
}

fn find_closing_tag(bytes: &[u8], from: usize, name: &str) -> Option<usize> {
    let needle = format!("</{name}");
    let pos = find_ascii_ci(bytes, from, needle.as_bytes())?;
    let offset = bytes[pos..].iter().position(|b| *b == b'>')?;
    Some(pos + offset + 1)
}

fn find_ascii_ci(haystack: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() || from >= haystack.len() {
        return None;
    }
    let last = haystack.len() - needle.len();
    let mut i = from;
    while i <= last {
        if haystack[i..i + needle.len()].eq_ignore_ascii_case(needle) {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn sanitize_field(raw: &str, cap: usize) -> Option<String> {
    let mut plain = strip_html_to_plain_definition(raw);
    if plain.chars().count() > cap {
        plain = plain.chars().take(cap).collect();
    }
    let trimmed = plain.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn sanitize_required(raw: &str, cap: usize) -> String {
    sanitize_field(raw, cap).unwrap_or_default()
}

// ---------------------------------------------------------------------------
// 2. Morphological lemma & inflection candidates
// ---------------------------------------------------------------------------

const SURROUNDING_PUNCTUATION: &[char] = &[
    '.', ',', '!', '?', ';', ':', '"', '\'', '(', ')', '[', ']', '{', '}', '“', '”', '‘', '’', '«',
    '»', '…', '—', '–', '*', '`', '<', '>',
];

/// Lowercase, trim and drop surrounding punctuation from a raw user query.
pub fn normalize_query(raw: &str) -> String {
    let trimmed = raw
        .trim()
        .trim_matches(|c: char| SURROUNDING_PUNCTUATION.contains(&c));
    trimmed.trim().to_lowercase()
}

fn is_lemma_consonant(ch: char) -> bool {
    matches!(
        ch.to_ascii_lowercase(),
        'b' | 'd' | 'g' | 'l' | 'm' | 'n' | 'p' | 'r' | 't' | 'z'
    )
}

fn push_candidate(out: &mut Vec<String>, candidate: String) {
    if candidate.chars().count() < 2 {
        return;
    }
    if !out.iter().any(|existing| existing == &candidate) {
        out.push(candidate);
    }
}

fn strip_suffix_and_undouble(word: &str, suffix: &str) -> Option<String> {
    let stem = word.strip_suffix(suffix)?;
    let mut chars: Vec<char> = stem.chars().collect();
    if chars.len() >= 2 {
        let last = chars[chars.len() - 1];
        let prev = chars[chars.len() - 2];
        if last == prev && is_lemma_consonant(last) {
            chars.pop();
            return Some(chars.into_iter().collect());
        }
    }
    None
}

/// Ordered, de-duplicated inflection candidates for a query, best first.
///
/// The exact normalized form always comes first; then regular `-s / -es / -ies / -ed / -ing /
/// -ly / -er / -est` reductions (including doubled-consonant and silent-`e` restorations),
/// and finally a small irregular table (`went -> go`, `children -> child`, ...).
pub fn candidate_lemmas(word: &str) -> Vec<String> {
    let normalized = normalize_query(word);
    let mut out: Vec<String> = Vec::with_capacity(10);
    if normalized.is_empty() {
        return out;
    }
    push_candidate(&mut out, normalized.clone());

    // Possessive form: "algorithm's" -> "algorithm".
    for possessive in ["'s", "’s"] {
        if let Some(stem) = normalized.strip_suffix(possessive) {
            push_candidate(&mut out, stem.to_string());
        }
    }

    if let Some(stem) = normalized
        .strip_suffix('s')
        .filter(|stem| !stem.ends_with('s') && !stem.is_empty())
    {
        push_candidate(&mut out, stem.to_string());
    }
    if let Some(stem) = normalized.strip_suffix("es") {
        push_candidate(&mut out, stem.to_string());
    }
    if let Some(stem) = normalized.strip_suffix("ies") {
        push_candidate(&mut out, format!("{stem}y"));
    }
    if let Some(stem) = normalized.strip_suffix("ied") {
        push_candidate(&mut out, format!("{stem}y"));
    }
    if let Some(stem) = normalized.strip_suffix("ed") {
        push_candidate(&mut out, stem.to_string());
        push_candidate(&mut out, format!("{stem}e"));
        if let Some(undoubled) = strip_suffix_and_undouble(&normalized, "ed") {
            push_candidate(&mut out, undoubled);
        }
    }
    if let Some(stem) = normalized.strip_suffix("ing") {
        push_candidate(&mut out, stem.to_string());
        push_candidate(&mut out, format!("{stem}e"));
        if let Some(undoubled) = strip_suffix_and_undouble(&normalized, "ing") {
            push_candidate(&mut out, undoubled);
        }
    }
    if let Some(stem) = normalized.strip_suffix("ily") {
        push_candidate(&mut out, format!("{stem}y"));
    }
    if let Some(stem) = normalized.strip_suffix("ly") {
        push_candidate(&mut out, stem.to_string());
    }
    if let Some(stem) = normalized.strip_suffix("ier") {
        push_candidate(&mut out, format!("{stem}y"));
    }
    if let Some(stem) = normalized.strip_suffix("est") {
        push_candidate(&mut out, stem.to_string());
        if let Some(undoubled) = strip_suffix_and_undouble(&normalized, "est") {
            push_candidate(&mut out, undoubled);
        }
    }
    if let Some(stem) = normalized.strip_suffix("iest") {
        push_candidate(&mut out, format!("{stem}y"));
    }
    if let Some(stem) = normalized.strip_suffix("er") {
        push_candidate(&mut out, stem.to_string());
        if let Some(undoubled) = strip_suffix_and_undouble(&normalized, "er") {
            push_candidate(&mut out, undoubled);
        }
    }

    if let Some(irregular) = irregular_lemma(&normalized) {
        push_candidate(&mut out, irregular.to_string());
    }

    out
}

fn irregular_lemma(word: &str) -> Option<&'static str> {
    const IRREGULARS: &[(&str, &str)] = &[
        ("am", "be"),
        ("are", "be"),
        ("is", "be"),
        ("was", "be"),
        ("were", "be"),
        ("been", "be"),
        ("being", "be"),
        ("has", "have"),
        ("had", "have"),
        ("having", "have"),
        ("does", "do"),
        ("did", "do"),
        ("done", "do"),
        ("doing", "do"),
        ("went", "go"),
        ("gone", "go"),
        ("goes", "go"),
        ("took", "take"),
        ("taken", "take"),
        ("wrote", "write"),
        ("written", "write"),
        ("thought", "think"),
        ("brought", "bring"),
        ("bought", "buy"),
        ("caught", "catch"),
        ("taught", "teach"),
        ("made", "make"),
        ("said", "say"),
        ("paid", "pay"),
        ("ran", "run"),
        ("saw", "see"),
        ("seen", "see"),
        ("gave", "give"),
        ("given", "give"),
        ("knew", "know"),
        ("known", "know"),
        ("found", "find"),
        ("spoke", "speak"),
        ("spoken", "speak"),
        ("began", "begin"),
        ("begun", "begin"),
        ("built", "build"),
        ("sent", "send"),
        ("spent", "spend"),
        ("left", "leave"),
        ("felt", "feel"),
        ("kept", "keep"),
        ("held", "hold"),
        ("met", "meet"),
        ("sold", "sell"),
        ("told", "tell"),
        ("won", "win"),
        ("lost", "lose"),
        ("grew", "grow"),
        ("grown", "grow"),
        ("drew", "draw"),
        ("drawn", "draw"),
        ("fell", "fall"),
        ("fallen", "fall"),
        ("chose", "choose"),
        ("chosen", "choose"),
        ("broke", "break"),
        ("broken", "break"),
        ("wore", "wear"),
        ("worn", "wear"),
        ("ate", "eat"),
        ("eaten", "eat"),
        ("drank", "drink"),
        ("drunk", "drink"),
        ("sang", "sing"),
        ("sung", "sing"),
        ("swam", "swim"),
        ("forgot", "forget"),
        ("forgotten", "forget"),
        ("understood", "understand"),
        ("arose", "arise"),
        ("arisen", "arise"),
        ("children", "child"),
        ("mice", "mouse"),
        ("geese", "goose"),
        ("feet", "foot"),
        ("teeth", "tooth"),
        ("men", "man"),
        ("women", "woman"),
        ("people", "person"),
        ("data", "datum"),
        ("criteria", "criterion"),
        ("phenomena", "phenomenon"),
        ("analyses", "analysis"),
        ("indices", "index"),
        ("matrices", "matrix"),
        ("vertices", "vertex"),
        ("lives", "life"),
        ("wives", "wife"),
        ("knives", "knife"),
        ("leaves", "leaf"),
        ("halves", "half"),
        ("wolves", "wolf"),
        ("selves", "self"),
        ("better", "good"),
        ("best", "good"),
        ("worse", "bad"),
        ("worst", "bad"),
    ];

    IRREGULARS
        .iter()
        .find(|(inflected, _)| *inflected == word)
        .map(|(_, lemma)| *lemma)
}

// ---------------------------------------------------------------------------
// 3. Built-in seed core dictionary
// ---------------------------------------------------------------------------

/// One embedded dictionary entry.
#[derive(Debug, Clone, Copy)]
pub struct BuiltinDictionaryEntry {
    pub word: &'static str,
    pub phonetic: &'static str,
    pub pos: &'static str,
    pub definition: &'static str,
    pub translation: &'static str,
}

const fn entry(
    word: &'static str,
    phonetic: &'static str,
    pos: &'static str,
    definition: &'static str,
    translation: &'static str,
) -> BuiltinDictionaryEntry {
    BuiltinDictionaryEntry {
        word,
        phonetic,
        pos,
        definition,
        translation,
    }
}

/// High-value English engineering / academic / literary vocabulary, available offline
/// before any external corpus is imported.
pub const BUILTIN_CORE_DICTIONARY: &[BuiltinDictionaryEntry] = &[
    entry(
        "aggregate",
        "/ˈæɡrɪɡət/",
        "n.",
        "A cluster of domain objects treated as one consistency boundary.",
        "聚合",
    ),
    entry(
        "algorithm",
        "/ˈælɡərɪðəm/",
        "n.",
        "A finite sequence of well-defined steps that solves a problem or performs a computation.",
        "算法",
    ),
    entry(
        "ambiguity",
        "/ˌæmbɪˈɡjuːəti/",
        "n.",
        "The quality of being open to more than one interpretation.",
        "歧义",
    ),
    entry(
        "annotation",
        "/ˌænəˈteɪʃən/",
        "n.",
        "A note or comment attached to a text or diagram.",
        "注释",
    ),
    entry(
        "append",
        "/əˈpend/",
        "v.",
        "To add something to the end of an existing sequence.",
        "追加",
    ),
    entry(
        "architecture",
        "/ˈɑːrkɪtektʃər/",
        "n.",
        "The structure and design of a system; the way components are organized and connected.",
        "架构；体系结构",
    ),
    entry(
        "arbitrary",
        "/ˈɑːrbɪtreri/",
        "adj.",
        "Based on random choice or personal judgement rather than on reason or system.",
        "任意的",
    ),
    entry(
        "aesthetic",
        "/esˈθetɪk/",
        "adj.",
        "Concerned with beauty or the appreciation of beauty.",
        "审美的",
    ),
    entry(
        "asynchronous",
        "/eɪˈsɪŋkrənəs/",
        "adj.",
        "Not occurring at the same time; allowing operations to proceed without waiting for one another.",
        "异步的",
    ),
    entry(
        "atom",
        "/ˈætəm/",
        "n.",
        "An indivisible unit; in data systems, the smallest value that cannot be split further.",
        "原子",
    ),
    entry(
        "atomic",
        "/əˈtɑːmɪk/",
        "adj.",
        "Indivisible; either fully completed or not performed at all.",
        "原子的",
    ),
    entry(
        "bandwidth",
        "/ˈbændwɪdθ/",
        "n.",
        "The maximum rate of data transfer across a connection.",
        "带宽",
    ),
    entry("batch", "/bætʃ/", "n.", "A group of items processed together as one unit.", "批次"),
    entry(
        "binary",
        "/ˈbaɪnəri/",
        "adj.",
        "Composed of two states, such as zero and one.",
        "二进制的",
    ),
    entry(
        "boundary",
        "/ˈbaʊndəri/",
        "n.",
        "A limit that separates one system or responsibility from another.",
        "边界",
    ),
    entry(
        "buffer",
        "/ˈbʌfər/",
        "n.",
        "A temporary storage area holding data that awaits processing.",
        "缓冲区",
    ),
    entry(
        "cache",
        "/kæʃ/",
        "n.",
        "A fast storage layer holding copies of data that are expensive to recompute.",
        "缓存",
    ),
    entry(
        "canonical",
        "/kəˈnɑːnɪkl/",
        "adj.",
        "Following an agreed standard form so that representations stay comparable.",
        "规范的；标准的",
    ),
    entry(
        "cascade",
        "/kæˈskeɪd/",
        "n.",
        "A chain of consequences triggered by a single change.",
        "级联",
    ),
    entry(
        "catharsis",
        "/kəˈθɑːrsɪs/",
        "n.",
        "The release of strong emotion that brings relief.",
        "宣泄",
    ),
    entry(
        "cluster",
        "/ˈklʌstər/",
        "n.",
        "A group of connected computers that work together as one system.",
        "集群",
    ),
    entry(
        "coherence",
        "/koʊˈhɪrəns/",
        "n.",
        "The quality of logical consistency and unity in a whole.",
        "连贯性",
    ),
    entry(
        "compression",
        "/kəmˈpreʃən/",
        "n.",
        "Encoding data in fewer bits than its plain representation requires.",
        "压缩",
    ),
    entry(
        "concurrency",
        "/kənˈkɜːrənsi/",
        "n.",
        "The ability of multiple tasks to make progress during the same period of time.",
        "并发",
    ),
    entry(
        "consensus",
        "/kənˈsensəs/",
        "n.",
        "General agreement among a group, especially on a single value in a distributed system.",
        "共识",
    ),
    entry(
        "consistency",
        "/kənˈsɪstənsi/",
        "n.",
        "The property that every reader observes the same, valid state.",
        "一致性",
    ),
    entry(
        "constraint",
        "/kənˈstreɪnt/",
        "n.",
        "A restriction that a design or value must satisfy.",
        "约束",
    ),
    entry(
        "convergence",
        "/kənˈvɜːrdʒəns/",
        "n.",
        "The process by which independent replicas reach the same state.",
        "收敛",
    ),
    entry(
        "correlation",
        "/ˌkɔːrəˈleɪʃən/",
        "n.",
        "A mutual relationship between two measurable quantities.",
        "相关性",
    ),
    entry(
        "credential",
        "/krəˈdenʃəl/",
        "n.",
        "Evidence of identity or authority, such as a password or token.",
        "凭证",
    ),
    entry(
        "cryptography",
        "/krɪpˈtɑːɡrəfi/",
        "n.",
        "The practice of securing information with mathematical techniques such as encryption and signatures.",
        "密码学",
    ),
    entry(
        "cursor",
        "/ˈkɜːrsər/",
        "n.",
        "A pointer that tracks a position within a sequence of data.",
        "游标",
    ),
    entry("decay", "/dɪˈkeɪ/", "v.", "To decrease gradually over time.", "衰减"),
    entry(
        "decomposition",
        "/ˌdiːkɑːmpəˈzɪʃən/",
        "n.",
        "The act of breaking a problem into smaller, tractable parts.",
        "分解",
    ),
    entry(
        "deduplicate",
        "/diːˈduːplɪkeɪt/",
        "v.",
        "To remove exact or near-exact duplicates from a collection.",
        "去重",
    ),
    entry(
        "denormalize",
        "/diːˈnɔːrməlaɪz/",
        "v.",
        "To deliberately introduce redundancy into a data model in exchange for speed.",
        "反规范化",
    ),
    entry(
        "dependency",
        "/dɪˈpendənsi/",
        "n.",
        "Something a component relies on in order to function.",
        "依赖",
    ),
    entry(
        "deprecated",
        "/ˈdeprəkeɪtɪd/",
        "adj.",
        "Still supported but discouraged in favour of a newer alternative.",
        "已弃用",
    ),
    entry(
        "deterministic",
        "/dɪˌtɜːrmɪˈnɪstɪk/",
        "adj.",
        "Producing exactly the same output for the same input every time, with no randomness.",
        "确定性的",
    ),
    entry(
        "discrete",
        "/dɪˈskriːt/",
        "adj.",
        "Individually separate and distinct rather than continuous.",
        "离散的",
    ),
    entry(
        "distributed",
        "/dɪˈstrɪbjuːtɪd/",
        "adj.",
        "Spread across multiple machines that communicate over a network.",
        "分布式的",
    ),
    entry(
        "durability",
        "/ˌdʊrəˈbɪləti/",
        "n.",
        "The guarantee that committed data survives process or machine failure.",
        "持久性",
    ),
    entry(
        "elastic",
        "/ɪˈlæstɪk/",
        "adj.",
        "Able to scale resources up and down with demand.",
        "弹性的",
    ),
    entry(
        "eloquence",
        "/ˈeləkwəns/",
        "n.",
        "Fluent, persuasive and expressive use of language.",
        "雄辩",
    ),
    entry(
        "embedded",
        "/ɪmˈbedɪd/",
        "adj.",
        "Contained within a larger host application or device.",
        "内嵌的",
    ),
    entry(
        "encryption",
        "/ɪnˈkrɪpʃən/",
        "n.",
        "The transformation of readable data into ciphertext.",
        "加密",
    ),
    entry("entropy", "/ˈentrəpi/", "n.", "A measure of unpredictability in a random source.", "熵"),
    entry("enumerate", "/ɪˈnuːməreɪt/", "v.", "To list items one by one.", "枚举"),
    entry(
        "ephemeral",
        "/ɪˈfemərəl/",
        "adj.",
        "Lasting for a very short time; transient.",
        "短暂的；易逝的",
    ),
    entry(
        "eventual",
        "/ɪˈventʃuəl/",
        "adj.",
        "Happening at the end of a process rather than immediately.",
        "最终的",
    ),
    entry(
        "explicit",
        "/ɪkˈsplɪsɪt/",
        "adj.",
        "Stated clearly and in detail, leaving no room for confusion.",
        "显式的",
    ),
    entry("extract", "/ɪkˈstrækt/", "v.", "To remove or obtain something from a source.", "提取"),
    entry(
        "fallback",
        "/ˈfɔːlbæk/",
        "n.",
        "A secondary option used when the primary option fails.",
        "回退",
    ),
    entry(
        "federation",
        "/ˌfedəˈreɪʃən/",
        "n.",
        "A group of independent systems that cooperate under shared protocols while keeping autonomy.",
        "联邦",
    ),
    entry(
        "fidelity",
        "/fɪˈdeləti/",
        "n.",
        "The degree to which a copy faithfully reproduces its original.",
        "保真度",
    ),
    entry("finite", "/ˈfaɪnaɪt/", "adj.", "Having definite limits.", "有限的"),
    entry("fragment", "/ˈfræɡmənt/", "n.", "A small part broken off from a whole.", "片段"),
    entry(
        "granularity",
        "/ˌɡrænjuˈlærəti/",
        "n.",
        "The scale at which something is subdivided.",
        "粒度",
    ),
    entry("hash", "/hæʃ/", "n.", "A fixed-size digest derived from arbitrary input.", "哈希"),
    entry(
        "heuristic",
        "/hjʊˈrɪstɪk/",
        "n.",
        "A practical rule of thumb that usually yields a good enough answer without guarantees.",
        "启发式",
    ),
    entry(
        "hierarchy",
        "/ˈhaɪərɑːrki/",
        "n.",
        "A ranking of items by levels of subordination.",
        "层级",
    ),
    entry(
        "hygiene",
        "/ˈhaɪdʒiːn/",
        "n.",
        "Practices that keep a system clean, consistent and safe.",
        "卫生",
    ),
    entry(
        "idempotent",
        "/ˌaɪdəmˈpoʊtənt/",
        "adj.",
        "Producing the same result whether applied once or many times.",
        "幂等的",
    ),
    entry("immutable", "/ɪˈmjuːtəbl/", "adj.", "Unable to be changed after creation.", "不可变的"),
    entry(
        "inference",
        "/ˈɪnfərəns/",
        "n.",
        "A conclusion drawn from evidence and reasoning.",
        "推理",
    ),
    entry(
        "ingestion",
        "/ɪnˈdʒestʃən/",
        "n.",
        "The process of taking external data into a system.",
        "摄取",
    ),
    entry(
        "inline",
        "/ˈɪnlaɪn/",
        "adj.",
        "Embedded directly within the surrounding content.",
        "行内的",
    ),
    entry(
        "integrity",
        "/ɪnˈteɡrəti/",
        "n.",
        "The state of being whole, complete and unaltered.",
        "完整性",
    ),
    entry(
        "interpolation",
        "/ɪnˌtɜːrpəˈleɪʃən/",
        "n.",
        "Estimating unknown values from surrounding known values.",
        "插值",
    ),
    entry(
        "invariant",
        "/ɪnˈveriənt/",
        "n.",
        "A property that must remain true before and after every operation.",
        "不变量",
    ),
    entry("iteration", "/ˌɪtəˈreɪʃən/", "n.", "One repetition of a repeated process.", "迭代"),
    entry(
        "journal",
        "/ˈdʒɜːrnl/",
        "n.",
        "An append-only record of changes used for recovery.",
        "日志",
    ),
    entry("latency", "/ˈleɪtənsi/", "n.", "The delay between a request and its response.", "延迟"),
    entry("lemma", "/ˈlemə/", "n.", "The canonical base form of a word.", "词元"),
    entry(
        "lexical",
        "/ˈleksɪkl/",
        "adj.",
        "Relating to the words or vocabulary of a language.",
        "词汇的",
    ),
    entry("lucid", "/ˈluːsɪd/", "adj.", "Clear, coherent and easy to understand.", "清晰的"),
    entry(
        "manifest",
        "/ˈmænɪfest/",
        "n.",
        "A file that lists the contents and integrity data of a package.",
        "清单",
    ),
    entry(
        "melancholy",
        "/ˈmelənkɑːli/",
        "n.",
        "A pensive sadness that often has no obvious cause.",
        "忧郁",
    ),
    entry(
        "metaphor",
        "/ˈmetəfɔːr/",
        "n.",
        "A figure of speech that transfers meaning from one domain to another.",
        "隐喻",
    ),
    entry(
        "migration",
        "/maɪˈɡreɪʃən/",
        "n.",
        "A controlled change to a data schema or to an environment.",
        "迁移",
    ),
    entry(
        "modular",
        "/ˈmɑːdʒələr/",
        "adj.",
        "Composed of interchangeable, self-contained parts.",
        "模块化的",
    ),
    entry(
        "monolith",
        "/ˈmɑːnəlɪθ/",
        "n.",
        "A single deployable application that contains all of its features.",
        "单体",
    ),
    entry(
        "monotonic",
        "/ˌmɑːnəˈtɑːnɪk/",
        "adj.",
        "Never decreasing (or never increasing) as the input advances.",
        "单调的",
    ),
    entry(
        "mutex",
        "/ˈmjuːteks/",
        "n.",
        "A locking primitive that grants exclusive access to a shared resource.",
        "互斥锁",
    ),
    entry(
        "namespace",
        "/ˈneɪmspeɪs/",
        "n.",
        "A container that keeps names unique and separate.",
        "命名空间",
    ),
    entry(
        "narrative",
        "/ˈnærətɪv/",
        "n.",
        "A spoken or written account of connected events.",
        "叙事",
    ),
    entry(
        "nonce",
        "/nɑːns/",
        "n.",
        "A value used only once so that a cryptographic operation stays unique.",
        "随机数",
    ),
    entry(
        "normalize",
        "/ˈnɔːrməlaɪz/",
        "v.",
        "To transform data into a consistent standard form.",
        "规范化",
    ),
    entry(
        "nuance",
        "/ˈnuːɑːns/",
        "n.",
        "A subtle difference in meaning, tone or expression.",
        "细微差别",
    ),
    entry(
        "opaque",
        "/oʊˈpeɪk/",
        "adj.",
        "Not transparent; whose internal details cannot be inspected.",
        "不透明的",
    ),
    entry(
        "optimistic",
        "/ˌɑːptɪˈmɪstɪk/",
        "adj.",
        "Assuming conflicts are rare and validating only at commit time.",
        "乐观的",
    ),
    entry(
        "orchestrate",
        "/ˈɔːrkɪstreɪt/",
        "v.",
        "To arrange and coordinate many parts so that they work together.",
        "编排；协调",
    ),
    entry(
        "orthogonal",
        "/ɔːˈrθɑːɡənl/",
        "adj.",
        "Independent in effect, so one may change without affecting the other.",
        "正交的",
    ),
    entry(
        "paradigm",
        "/ˈpærədaɪm/",
        "n.",
        "A typical model or pattern of thinking within a field.",
        "范式",
    ),
    entry("payload", "/ˈpeɪloʊd/", "n.", "The meaningful data carried by a message.", "有效载荷"),
    entry(
        "pipeline",
        "/ˈpaɪplaɪn/",
        "n.",
        "A sequence of processing stages through which data flows.",
        "流水线",
    ),
    entry("plaintext", "/ˈpleɪntekst/", "n.", "Data in its original, unencrypted form.", "明文"),
    entry(
        "poignant",
        "/ˈpɔɪnjənt/",
        "adj.",
        "Evoking a keen sense of sadness or regret.",
        "令人心酸的",
    ),
    entry(
        "polymorphism",
        "/ˌpɑːliˈmɔːrfɪzəm/",
        "n.",
        "The ability of one interface to stand for many concrete types.",
        "多态",
    ),
    entry(
        "predicate",
        "/ˈpredɪkət/",
        "n.",
        "A condition that evaluates to either true or false.",
        "谓词",
    ),
    entry(
        "projection",
        "/prəˈdʒekʃən/",
        "n.",
        "A derived view of state built by replaying events.",
        "投影",
    ),
    entry(
        "protocol",
        "/ˈproʊtəkɔːl/",
        "n.",
        "An agreed set of rules for communication between systems.",
        "协议",
    ),
    entry(
        "quantize",
        "/ˈkwɑːntaɪz/",
        "v.",
        "To map continuous values onto discrete steps.",
        "量化",
    ),
    entry(
        "quorum",
        "/ˈkwɔːrəm/",
        "n.",
        "The minimum number of members that must take part for a decision to be valid.",
        "法定人数；法定多数",
    ),
    entry("quotient", "/ˈkwoʊʃənt/", "n.", "The result of one quantity divided by another.", "商"),
    entry(
        "redundancy",
        "/rɪˈdʌndənsi/",
        "n.",
        "Duplication kept deliberately so that failures can be survived.",
        "冗余",
    ),
    entry("replica", "/ˈreplɪkə/", "n.", "A copy of a database kept on another node.", "副本"),
    entry(
        "repository",
        "/rɪˈpɑːzɪtɔːri/",
        "n.",
        "A managed store for code, artifacts or data.",
        "仓库",
    ),
    entry(
        "resilience",
        "/rɪˈzɪliəns/",
        "n.",
        "The capacity to recover quickly from failure or change.",
        "韧性",
    ),
    entry("rhetoric", "/ˈretərɪk/", "n.", "The art of persuasive speaking or writing.", "修辞"),
    entry(
        "rotation",
        "/roʊˈteɪʃən/",
        "n.",
        "The regular replacement of a secret or a file.",
        "轮换",
    ),
    entry(
        "sanitization",
        "/ˌsænətaɪˈzeɪʃən/",
        "n.",
        "The process of cleaning untrusted input so that it cannot cause harm.",
        "清洗；消毒",
    ),
    entry(
        "scalar",
        "/ˈskeɪlər/",
        "n.",
        "A single value rather than a collection of values.",
        "标量",
    ),
    entry(
        "scaffold",
        "/ˈskæfoʊld/",
        "n.",
        "A temporary supporting structure used during construction.",
        "脚手架",
    ),
    entry(
        "schema",
        "/ˈskiːmə/",
        "n.",
        "A formal description of data structures and their constraints.",
        "模式",
    ),
    entry(
        "semaphore",
        "/ˈseməfɔːr/",
        "n.",
        "A counter used to limit how many tasks may access a resource at once.",
        "信号量",
    ),
    entry("semantics", "/sɪˈmæntɪks/", "n.", "The meaning of symbols and expressions.", "语义"),
    entry(
        "serendipity",
        "/ˌserənˈdɪpəti/",
        "n.",
        "The occurrence of a happy discovery by chance.",
        "机缘巧合",
    ),
    entry(
        "serialization",
        "/ˌsɪriəlaɪˈzeɪʃən/",
        "n.",
        "The conversion of data structures into a transportable format and back again.",
        "序列化",
    ),
    entry("shard", "/ʃɑːrd/", "n.", "A horizontal partition of a dataset.", "分片"),
    entry("snapshot", "/ˈsnæpʃɑːt/", "n.", "A consistent point-in-time copy of state.", "快照"),
    entry(
        "solitude",
        "/ˈsɑːlɪtuːd/",
        "n.",
        "The state of being alone, often by deliberate choice.",
        "独处",
    ),
    entry("sparse", "/spɑːrs/", "adj.", "Thinly distributed; mostly empty.", "稀疏的"),
    entry("stable", "/ˈsteɪbl/", "adj.", "Not changing, or resistant to perturbation.", "稳定的"),
    entry("stall", "/stɔːl/", "v.", "To stop making progress.", "停滞"),
    entry(
        "starvation",
        "/stɑːrˈveɪʃən/",
        "n.",
        "A state in which a task never receives the resources it needs to run.",
        "饥饿",
    ),
    entry(
        "stochastic",
        "/stəˈkæstɪk/",
        "adj.",
        "Randomly determined; involving probability.",
        "随机的",
    ),
    entry(
        "sublime",
        "/səˈblaɪm/",
        "adj.",
        "Of such excellence or beauty as to inspire awe.",
        "崇高的",
    ),
    entry(
        "substrate",
        "/ˈsʌbstreɪt/",
        "n.",
        "The underlying layer on which something operates.",
        "基底",
    ),
    entry("suffix", "/ˈsʌfɪks/", "n.", "A morpheme added at the end of a word.", "后缀"),
    entry(
        "synchronous",
        "/ˈsɪŋkrənəs/",
        "adj.",
        "Occurring at the same time; blocking until completion.",
        "同步的",
    ),
    entry(
        "synthesis",
        "/ˈsɪnθəsɪs/",
        "n.",
        "The combination of separate elements into a coherent whole.",
        "综合；合成",
    ),
    entry(
        "syntax",
        "/ˈsɪntæks/",
        "n.",
        "The rules that govern the structure of expressions.",
        "语法",
    ),
    entry(
        "telemetry",
        "/təˈlemətri/",
        "n.",
        "Automatic measurement and transmission of data from remote systems.",
        "遥测",
    ),
    entry("tenant", "/ˈtenənt/", "n.", "An isolated customer sharing a physical system.", "租户"),
    entry(
        "threshold",
        "/ˈθreʃhoʊld/",
        "n.",
        "A boundary at which a state or behaviour changes.",
        "阈值",
    ),
    entry(
        "throughput",
        "/ˈθruːpʊt/",
        "n.",
        "The amount of work completed per unit of time.",
        "吞吐量",
    ),
    entry(
        "tombstone",
        "/ˈtuːmstoʊn/",
        "n.",
        "A marker recording that a record was deleted.",
        "墓碑",
    ),
    entry(
        "topology",
        "/təˈpɑːlədʒi/",
        "n.",
        "The arrangement of nodes and links in a network.",
        "拓扑",
    ),
    entry(
        "transaction",
        "/trænˈzækʃən/",
        "n.",
        "A unit of work that either fully succeeds or fully fails.",
        "事务",
    ),
    entry("truncate", "/ˈtrʌŋkeɪt/", "v.", "To shorten something by cutting off its end.", "截断"),
    entry("tuple", "/ˈtuːpl/", "n.", "An ordered list of fixed-length values.", "元组"),
    entry("ubiquitous", "/juːˈbɪkwɪtəs/", "adj.", "Present everywhere at once.", "无处不在的"),
    entry("ubiquity", "/juːˈbɪkwəti/", "n.", "The state of being present everywhere.", "普遍存在"),
    entry("verbatim", "/vɜːrˈbeɪtɪm/", "adv.", "Exactly as written or spoken.", "逐字地"),
    entry("verify", "/ˈverɪfaɪ/", "v.", "To check that something is true or correct.", "验证"),
    entry(
        "vocabulary",
        "/voʊˈkæbjəleri/",
        "n.",
        "The set of words known or used by a person or a system.",
        "词汇",
    ),
    entry(
        "volatile",
        "/ˈvɑːlətl/",
        "adj.",
        "Liable to change unexpectedly; lost when power is removed.",
        "易变的",
    ),
    entry(
        "watermark",
        "/ˈwɔːtərmɑːrk/",
        "n.",
        "A marker recording how far a process has advanced.",
        "水位标记",
    ),
    entry(
        "workload",
        "/ˈwɜːrkloʊd/",
        "n.",
        "The amount of work a system must perform.",
        "工作负载",
    ),
    entry(
        "zero-knowledge",
        "/ˌzɪroʊ ˈnɑːlɪdʒ/",
        "adj.",
        "Proving a statement without revealing the underlying secret.",
        "零知识",
    ),
];

fn builtin_to_entry(entry: &BuiltinDictionaryEntry) -> DictionaryEntry {
    DictionaryEntry {
        word: entry.word.to_string(),
        lemma: entry.word.to_ascii_lowercase(),
        phonetic: Some(entry.phonetic.to_string()),
        pos: Some(entry.pos.to_string()),
        definition: entry.definition.to_string(),
        translation: Some(entry.translation.to_string()),
        exchange: None,
    }
}

fn builtin_exact(word_lower: &str) -> Option<DictionaryEntry> {
    BUILTIN_CORE_DICTIONARY
        .iter()
        .find(|entry| entry.word.eq_ignore_ascii_case(word_lower))
        .map(builtin_to_entry)
}

fn builtin_prefix(prefix: &str) -> Vec<DictionaryEntry> {
    BUILTIN_CORE_DICTIONARY
        .iter()
        .filter(|entry| entry.word.to_ascii_lowercase().starts_with(prefix))
        .map(builtin_to_entry)
        .collect()
}

// ---------------------------------------------------------------------------
// 4. Importer
// ---------------------------------------------------------------------------

/// Import a dictionary corpus (`tsv` / `stardict_tsv` / `csv` / `json`) into the local
/// `dictionary_entries` operational table in a single transaction.
pub fn import_dictionary_corpus(
    store: &UserStore,
    req: &ImportDictionaryRequest,
) -> LumiResult<ImportDictionaryResponse> {
    if req.content.len() > MAX_DICTIONARY_IMPORT_BYTES {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            format!(
                "Dictionary import payload exceeds {} MiB",
                MAX_DICTIONARY_IMPORT_BYTES / (1024 * 1024)
            ),
        ));
    }
    if req.content.trim().is_empty() {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Dictionary import payload is empty",
        ));
    }

    let format = req.format.trim().to_ascii_lowercase();
    let entries = match format.as_str() {
        "tsv" | "stardict_tsv" | "stardict" | "txt" => parse_tsv_corpus(&req.content),
        "csv" | "ecdict_csv" => parse_csv_corpus(&req.content),
        "json" => parse_json_corpus(&req.content)?,
        other => {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                format!("Unsupported dictionary format: {other}"),
            ))
        }
    };

    if entries.len() > MAX_DICTIONARY_IMPORT_ROWS {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            format!(
                "Dictionary import contains {} rows, exceeding the {MAX_DICTIONARY_IMPORT_ROWS} row limit",
                entries.len()
            ),
        ));
    }
    if entries.is_empty() {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Dictionary import contained no usable entries",
        ));
    }

    let imported_entries = entries.len();
    let total_entries = store.with_immediate_tx(|tx| {
        let mut stmt = tx.prepare(
            "INSERT INTO dictionary_entries
                (word_lower, word, phonetic, pos, definition, translation, exchange)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(word_lower) DO UPDATE SET
                word = excluded.word,
                phonetic = excluded.phonetic,
                pos = excluded.pos,
                definition = excluded.definition,
                translation = excluded.translation,
                exchange = excluded.exchange",
        )?;
        for entry in &entries {
            stmt.execute(params![
                entry.lemma,
                entry.word,
                entry.phonetic,
                entry.pos,
                entry.definition,
                entry.translation,
                entry.exchange,
            ])?;
        }
        drop(stmt);
        let total: i64 = tx.query_row("SELECT COUNT(*) FROM dictionary_entries", [], |row| {
            row.get(0)
        })?;
        Ok(total.max(0) as usize)
    })?;

    Ok(ImportDictionaryResponse {
        imported_entries,
        total_entries,
    })
}

fn build_entry(
    word: &str,
    phonetic: &str,
    definition: &str,
    translation: &str,
    pos: &str,
    exchange: &str,
) -> Option<DictionaryEntry> {
    let word = sanitize_required(word, MAX_WORD_CHARS);
    if word.is_empty() {
        return None;
    }
    let definition = sanitize_required(definition, MAX_DEFINITION_CHARS);
    if definition.is_empty() {
        return None;
    }
    Some(DictionaryEntry {
        lemma: word.to_lowercase(),
        word,
        phonetic: sanitize_field(phonetic, MAX_PHONETIC_CHARS),
        pos: sanitize_field(pos, MAX_POS_CHARS),
        definition,
        translation: sanitize_field(translation, MAX_DEFINITION_CHARS),
        exchange: sanitize_field(exchange, MAX_EXCHANGE_CHARS),
    })
}

fn parse_tsv_corpus(content: &str) -> Vec<DictionaryEntry> {
    let mut out = Vec::new();
    for (index, raw_line) in content.lines().enumerate() {
        let line = raw_line.trim_end_matches('\r');
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.split('\t').collect();
        if index == 0
            && fields
                .first()
                .map(|field| field.trim().eq_ignore_ascii_case("word"))
                .unwrap_or(false)
        {
            continue;
        }
        let entry = match fields.len() {
            0 | 1 => continue,
            2 => build_entry(fields[0], "", fields[1], "", "", ""),
            3 => build_entry(fields[0], fields[1], fields[2], "", "", ""),
            _ => build_entry(fields[0], fields[1], fields[2], fields[3], "", ""),
        };
        if let Some(entry) = entry {
            out.push(entry);
        }
        if out.len() > MAX_DICTIONARY_IMPORT_ROWS {
            break;
        }
    }
    out
}

fn parse_csv_corpus(content: &str) -> Vec<DictionaryEntry> {
    let records = parse_csv_records(content);
    let mut out = Vec::new();
    if records.is_empty() {
        return out;
    }

    let header: Option<Vec<String>> = records
        .first()
        .filter(|first| {
            first
                .first()
                .map(|field| field.trim().eq_ignore_ascii_case("word"))
                .unwrap_or(false)
        })
        .map(|first| {
            first
                .iter()
                .map(|field| field.trim().to_ascii_lowercase())
                .collect()
        });
    let start = if header.is_some() { 1usize } else { 0usize };

    for record in records.iter().skip(start) {
        if record.iter().all(|field| field.trim().is_empty()) {
            continue;
        }
        let entry = match header.as_ref() {
            Some(columns) => {
                let get = |name: &str| -> &str {
                    columns
                        .iter()
                        .position(|column| column == name)
                        .and_then(|index| record.get(index))
                        .map(|value| value.as_str())
                        .unwrap_or("")
                };
                build_entry(
                    get("word"),
                    get("phonetic"),
                    get("definition"),
                    get("translation"),
                    get("pos"),
                    get("exchange"),
                )
            }
            None => match record.len() {
                0 | 1 => None,
                2 => build_entry(&record[0], "", &record[1], "", "", ""),
                3 => build_entry(&record[0], &record[1], &record[2], "", "", ""),
                _ => build_entry(
                    &record[0],
                    &record[1],
                    &record[2],
                    &record[3],
                    record.get(4).map(|value| value.as_str()).unwrap_or(""),
                    record.get(5).map(|value| value.as_str()).unwrap_or(""),
                ),
            },
        };
        if let Some(entry) = entry {
            out.push(entry);
        }
        if out.len() > MAX_DICTIONARY_IMPORT_ROWS {
            break;
        }
    }
    out
}

/// RFC 4180 record splitter: quoted fields, doubled quotes, embedded newlines, CRLF or LF.
fn parse_csv_records(content: &str) -> Vec<Vec<String>> {
    let mut records: Vec<Vec<String>> = Vec::new();
    let mut record: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    let mut field_touched = false;
    let mut chars = content.chars().peekable();

    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                field.push(ch);
            }
            continue;
        }

        match ch {
            '"' if !field_touched => {
                in_quotes = true;
                field_touched = true;
                field.clear();
            }
            ',' => {
                record.push(std::mem::take(&mut field));
                field_touched = false;
            }
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                record.push(std::mem::take(&mut field));
                field_touched = false;
                push_csv_record(&mut records, &mut record);
            }
            '\n' => {
                record.push(std::mem::take(&mut field));
                field_touched = false;
                push_csv_record(&mut records, &mut record);
            }
            _ => {
                field.push(ch);
                field_touched = true;
            }
        }
    }

    if !field.is_empty() || !record.is_empty() {
        record.push(field);
        push_csv_record(&mut records, &mut record);
    }
    records
}

fn push_csv_record(records: &mut Vec<Vec<String>>, record: &mut Vec<String>) {
    let taken = std::mem::take(record);
    if taken.len() == 1 && taken[0].trim().is_empty() {
        return;
    }
    if taken.is_empty() {
        return;
    }
    records.push(taken);
}

fn parse_json_corpus(content: &str) -> LumiResult<Vec<DictionaryEntry>> {
    let value: serde_json::Value = serde_json::from_str(content).map_err(|err| {
        LumiError::new(
            ErrorCode::ValidationFailed,
            format!("Invalid dictionary JSON payload: {err}"),
        )
    })?;

    let raw_entries = match value {
        serde_json::Value::Array(items) => items,
        serde_json::Value::Object(mut map) => match map.remove("entries") {
            Some(serde_json::Value::Array(items)) => items,
            _ => {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "Dictionary JSON payload must be an array of entries",
                ))
            }
        },
        _ => {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                "Dictionary JSON payload must be an array of entries",
            ))
        }
    };

    if raw_entries.len() > MAX_DICTIONARY_IMPORT_ROWS {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            format!(
                "Dictionary JSON payload contains {} rows, exceeding the {MAX_DICTIONARY_IMPORT_ROWS} row limit",
                raw_entries.len()
            ),
        ));
    }

    let mut out = Vec::with_capacity(raw_entries.len());
    for item in raw_entries {
        let parsed: DictionaryEntry = serde_json::from_value(item).map_err(|err| {
            LumiError::new(
                ErrorCode::ValidationFailed,
                format!("Invalid dictionary JSON entry: {err}"),
            )
        })?;
        if let Some(entry) = build_entry(
            &parsed.word,
            parsed.phonetic.as_deref().unwrap_or(""),
            &parsed.definition,
            parsed.translation.as_deref().unwrap_or(""),
            parsed.pos.as_deref().unwrap_or(""),
            parsed.exchange.as_deref().unwrap_or(""),
        ) {
            out.push(entry);
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// 5. Lookup
// ---------------------------------------------------------------------------

fn row_to_entry(row: &rusqlite::Row<'_>) -> rusqlite::Result<DictionaryEntry> {
    Ok(DictionaryEntry {
        word: row.get(0)?,
        lemma: row.get(1)?,
        phonetic: row.get(2)?,
        pos: row.get(3)?,
        definition: row.get(4)?,
        translation: row.get(5)?,
        exchange: row.get(6)?,
    })
}

const ENTRY_COLUMNS: &str = "word, word_lower, phonetic, pos, definition, translation, exchange";

fn fetch_entry_by_lower(
    conn: &rusqlite::Connection,
    word_lower: &str,
) -> LumiResult<Option<DictionaryEntry>> {
    let sql = format!("SELECT {ENTRY_COLUMNS} FROM dictionary_entries WHERE word_lower = ?1");
    let found = conn
        .query_row(&sql, params![word_lower], row_to_entry)
        .optional()?;
    Ok(found)
}

fn prefix_upper_bound(prefix: &str) -> Option<String> {
    let mut chars: Vec<char> = prefix.chars().collect();
    while let Some(last) = chars.pop() {
        if let Some(next) = char::from_u32(u32::from(last).saturating_add(1)) {
            let mut out: String = chars.into_iter().collect();
            out.push(next);
            return Some(out);
        }
    }
    None
}

fn prefix_entries(
    conn: &rusqlite::Connection,
    prefix: &str,
    limit: usize,
) -> LumiResult<Vec<DictionaryEntry>> {
    let Some(upper) = prefix_upper_bound(prefix) else {
        return Ok(Vec::new());
    };
    let sql = format!(
        "SELECT {ENTRY_COLUMNS} FROM dictionary_entries
         WHERE word_lower >= ?1 AND word_lower < ?2
         ORDER BY word_lower ASC
         LIMIT ?3"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![prefix, upper, limit as i64], row_to_entry)?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

/// Resolve a query against the local corpus first, then the built-in core dictionary,
/// and finally return prefix-search suggestions for the reader UI.
pub fn lookup_word(
    store: &UserStore,
    raw_query: &str,
    limit: usize,
) -> LumiResult<DictionaryLookupResponse> {
    let limit = limit.clamp(1, MAX_SUGGESTIONS);
    let query = raw_query.trim().to_string();
    let normalized_query = normalize_query(&query);
    let candidates = candidate_lemmas(&query);

    if normalized_query.is_empty() {
        return Ok(DictionaryLookupResponse {
            query,
            normalized_query,
            exact: None,
            suggestions: Vec::new(),
        });
    }

    let (mut exact, mut suggestions) = store.with_connection(|conn| {
        let mut exact = None;
        for candidate in &candidates {
            if let Some(entry) = fetch_entry_by_lower(conn, candidate)? {
                exact = Some(entry);
                break;
            }
        }
        let suggestions = prefix_entries(conn, &normalized_query, MAX_SUGGESTIONS)?;
        Ok((exact, suggestions))
    })?;

    if exact.is_none() {
        for candidate in &candidates {
            if let Some(entry) = builtin_exact(candidate) {
                exact = Some(entry);
                break;
            }
        }
    }

    for entry in builtin_prefix(&normalized_query) {
        if suggestions.len() >= MAX_SUGGESTIONS {
            break;
        }
        let already_present = suggestions
            .iter()
            .any(|existing| existing.lemma.eq_ignore_ascii_case(&entry.lemma));
        if !already_present {
            suggestions.push(entry);
        }
    }

    suggestions.sort_by(|left, right| left.lemma.cmp(&right.lemma));
    suggestions.dedup_by(|left, right| left.lemma == right.lemma);
    suggestions.truncate(limit);

    Ok(DictionaryLookupResponse {
        query,
        normalized_query,
        exact,
        suggestions,
    })
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use tempfile::tempdir;

    use super::*;

    fn import(store: &UserStore, format: &str, content: &str) -> ImportDictionaryResponse {
        let request = ImportDictionaryRequest {
            format: format.to_string(),
            content: content.to_string(),
        };
        import_dictionary_corpus(store, &request).unwrap()
    }

    #[test]
    fn strips_html_and_script_payloads() {
        let raw = "<script>alert(1)</script><b>noun</b>";
        assert_eq!(strip_html_to_plain_definition(raw), "noun");

        let raw = "<font color=\"red\">架构</font><br>design<br/>structure";
        assert_eq!(
            strip_html_to_plain_definition(raw),
            "架构\ndesign\nstructure"
        );

        let styled = "<style>body{}</style>plain\u{7}text";
        assert_eq!(strip_html_to_plain_definition(styled), "plaintext");
        assert!(!strip_html_to_plain_definition("<SCRIPT>x</SCRIPT>ok").contains('<'));
    }

    #[test]
    fn definition_length_is_capped() {
        let raw = "a".repeat(MAX_DEFINITION_CHARS * 3);
        let plain = strip_html_to_plain_definition(&raw);
        assert_eq!(plain.chars().count(), MAX_DEFINITION_CHARS);
    }

    #[test]
    fn resolves_inflected_forms_to_lemmas() {
        assert!(candidate_lemmas("orchestrating").contains(&"orchestrate".to_string()));
        assert!(candidate_lemmas("algorithms").contains(&"algorithm".to_string()));
        assert!(candidate_lemmas("Running").contains(&"run".to_string()));
        assert!(candidate_lemmas("stopped").contains(&"stop".to_string()));
        assert!(candidate_lemmas("studies").contains(&"study".to_string()));
        assert!(candidate_lemmas("children").contains(&"child".to_string()));
        assert!(candidate_lemmas("went").contains(&"go".to_string()));
        assert_eq!(candidate_lemmas("“Architecture”")[0], "architecture");
        assert!(candidate_lemmas("").is_empty());
    }

    #[test]
    fn imports_tsv_csv_and_json_corpora() {
        let dir = tempdir().unwrap();
        let store = UserStore::open_empty(dir.path().join("user.sqlite")).unwrap();

        let tsv = "orchestrate\t/ˈɔːrkɪstreɪt/\t<b>v.</b> arrange parts\t编排\n\
                   latency\t/ˈleɪtənsi/\t<b>n.</b> delay\t延迟\n";
        let response = import(&store, "tsv", tsv);
        assert_eq!(response.imported_entries, 2);
        assert_eq!(response.total_entries, 2);

        let csv = "word,phonetic,definition,translation,pos,exchange\n\
                   algorithm,/ˈælɡərɪðəm/,<script>alert(1)</script>finite sequence,算法,n.,\n";
        let response = import(&store, "csv", csv);
        assert_eq!(response.imported_entries, 1);
        assert_eq!(response.total_entries, 3);

        let json = r#"[{"word":"ephemeral","lemma":"ephemeral","phonetic":"/ɪˈfemərəl/","pos":"adj.","definition":"<b>short-lived</b>","translation":"短暂的","exchange":null}]"#;
        let response = import(&store, "json", json);
        assert_eq!(response.imported_entries, 1);
        assert_eq!(response.total_entries, 4);

        let lookup = lookup_word(&store, "Algorithms", 10).unwrap();
        let exact = lookup.exact.expect("exact entry");
        assert_eq!(exact.word, "algorithm");
        assert_eq!(exact.definition, "finite sequence");
        assert!(!exact.definition.contains('<'));

        let lookup = lookup_word(&store, "ephemeral", 10).unwrap();
        assert_eq!(lookup.exact.unwrap().definition, "short-lived");

        let lookup = lookup_word(&store, "orch", 10).unwrap();
        assert!(lookup
            .suggestions
            .iter()
            .any(|entry| entry.word == "orchestrate"));
    }

    #[test]
    fn falls_back_to_builtin_dictionary_offline() {
        let dir = tempdir().unwrap();
        let store = UserStore::open_empty(dir.path().join("user.sqlite")).unwrap();

        let lookup = lookup_word(&store, "Consensus", 5).unwrap();
        let exact = lookup.exact.expect("builtin entry");
        assert_eq!(exact.word, "consensus");
        assert_eq!(exact.lemma, "consensus");
        assert!(exact.translation.as_deref().unwrap_or("").contains("共识"));

        assert!(lookup_word(&store, "idempotent", 5)
            .unwrap()
            .exact
            .is_some());
        assert!(lookup_word(&store, "zero-knowledge", 5)
            .unwrap()
            .exact
            .is_some());

        let lookup = lookup_word(&store, "tel", 5).unwrap();
        assert!(lookup
            .suggestions
            .iter()
            .any(|entry| entry.word == "telemetry"));
        assert!(lookup.suggestions.len() <= 5);

        let empty = lookup_word(&store, "   ", 5).unwrap();
        assert!(empty.exact.is_none());
        assert!(empty.suggestions.is_empty());
    }

    #[test]
    fn rejects_oversized_or_unknown_imports() {
        let dir = tempdir().unwrap();
        let store = UserStore::open_empty(dir.path().join("user.sqlite")).unwrap();

        let unknown = ImportDictionaryRequest {
            format: "yaml".into(),
            content: "word: value".into(),
        };
        let err = import_dictionary_corpus(&store, &unknown).unwrap_err();
        assert_eq!(err.code(), ErrorCode::ValidationFailed);

        let not_an_array = ImportDictionaryRequest {
            format: "json".into(),
            content: "{\"nope\":1}".into(),
        };
        let err = import_dictionary_corpus(&store, &not_an_array).unwrap_err();
        assert_eq!(err.code(), ErrorCode::ValidationFailed);

        let empty_rows = ImportDictionaryRequest {
            format: "tsv".into(),
            content: "# only a comment\n".into(),
        };
        let err = import_dictionary_corpus(&store, &empty_rows).unwrap_err();
        assert_eq!(err.code(), ErrorCode::ValidationFailed);
    }
}
