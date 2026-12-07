//! Vocabulary engine: deterministic card identity and a pure functional FSRS-5 scheduler.
//!
//! Two invariants drive this module:
//!
//! 1. **Deterministic identity (Gate 1 / H12)** — [`deterministic_vocab_card_id`] derives the
//!    card id from `(language, normalized lemma)` only, so two devices that add the same word
//!    converge on the exact same card instead of duplicating it during multi-peer sync.
//! 2. **Pure scheduling** — [`schedule_fsrs5_review`] is a deterministic function of
//!    `(previous_state, rating, reviewed_at_ms)`. It never reads the wall clock, so
//!    `RecordVocabReview` can carry a pre-computed FSRS snapshot and `apply_event` never needs
//!    floating-point math. Every float is clamped, so `NaN` / `Infinity` can never reach JSON.

use rusqlite::{params, OptionalExtension};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::db::user::UserStore;
use crate::error::{ErrorCode, LumiError, LumiResult};
use crate::models::{
    DomainCommand, EventActor, FsrsMemoryState, ReviewVocabCardRequest, ReviewVocabCardResponse,
    VocabCard, VocabCardState, VocabReviewRating, VocabReviewRecord, VocabStatsSnapshot,
};

/// Standard FSRS-5 default parameters (19 weights).
pub const FSRS5_DEFAULT_WEIGHTS: [f64; 19] = [
    0.40255, 1.18385, 3.173, 15.69105, 7.1949, 0.5345, 1.4604, 0.0046, 1.54575, 0.1192, 1.01925,
    1.9395, 0.11, 0.29605, 2.2698, 0.2315, 2.9898, 0.51655, 0.6621,
];
/// Target recall probability used to convert stability into a review interval.
pub const FSRS5_DESIRED_RETENTION: f64 = 0.90;
/// Forgetting-curve decay (`R(t, S) = (1 + FACTOR * t / S) ^ DECAY`).
pub const FSRS5_DECAY: f64 = -0.5;
/// Forgetting-curve factor (`19 / 81`).
pub const FSRS5_FACTOR: f64 = 19.0 / 81.0;

/// Prefix that namespaces every generated vocabulary card id.
pub const VOCAB_CARD_ID_PREFIX: &str = "vc_";
/// Maximum number of cards returned by [`list_vocab_cards`].
pub const MAX_VOCAB_CARDS: usize = 10_000;

/// Milliseconds in one day (shared by the scheduler and the API layer).
pub const DAY_MS: i64 = 24 * 60 * 60 * 1_000;
const DAY_MS_F: f64 = 86_400_000.0;
const MIN_STABILITY: f64 = 0.01;
const MAX_STABILITY: f64 = 36_500.0;
const MIN_DIFFICULTY: f64 = 1.0;
const MAX_DIFFICULTY: f64 = 10.0;
const DEFAULT_DIFFICULTY: f64 = 5.0;
const MAX_SCHEDULED_DAYS: f64 = 36_500.0;
const MIN_REVIEW_DAYS: f64 = 1.0;
const ORDER_STEP: f64 = 1.02;
const AGAIN_STEP_DAYS: f64 = 5.0 / 1_440.0;
const HARD_STEP_DAYS: f64 = 15.0 / 1_440.0;
const MAX_CONTEXT_CHARS: usize = 2048;

// ---------------------------------------------------------------------------
// 1. Deterministic card identity (Gate 1 / H12)
// ---------------------------------------------------------------------------

/// Deterministic vocabulary card id: `vc_<uuidv8>`.
///
/// `SHA-256("lumi:vocab:v1:" || lang_lower || ":" || lemma_lower)`, first 16 bytes, stamped as
/// an RFC 9562 UUIDv8 (version nibble `0x8`, RFC 4122 variant `0b10`). Two devices that add the
/// same lemma in the same language therefore mint byte-identical card ids.
pub fn deterministic_vocab_card_id(normalized_lemma: &str, lang: &str) -> String {
    let lang = lang.trim().to_ascii_lowercase();
    let lemma = normalize_vocab_lemma(normalized_lemma);

    let mut hasher = Sha256::new();
    hasher.update(b"lumi:vocab:v1:");
    hasher.update(lang.as_bytes());
    hasher.update(b":");
    hasher.update(lemma.as_bytes());
    let digest = hasher.finalize();

    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    // RFC 9562 UUID version 8 (custom, SHA-256 derived).
    bytes[6] = (bytes[6] & 0x0f) | 0x80;
    // RFC 4122 variant: 0b10xx_xxxx.
    bytes[8] = (bytes[8] & 0x3f) | 0x80;

    format!("{VOCAB_CARD_ID_PREFIX}{}", Uuid::from_bytes(bytes))
}

/// Lowercase, trim and drop surrounding punctuation so the same surface form always hashes
/// to the same card id.
pub fn normalize_vocab_lemma(word: &str) -> String {
    const PUNCTUATION: &[char] = &[
        '.', ',', '!', '?', ';', ':', '"', '\'', '(', ')', '[', ']', '{', '}', '“', '”', '‘', '’',
        '«', '»', '…', '—', '–', '*', '`', '<', '>',
    ];
    word.trim()
        .trim_matches(|c: char| PUNCTUATION.contains(&c))
        .trim()
        .to_lowercase()
}

// ---------------------------------------------------------------------------
// 2. Pure functional FSRS-5 scheduler
// ---------------------------------------------------------------------------

/// A brand-new card that is due immediately.
pub fn initial_fsrs_state(now_ms: i64) -> FsrsMemoryState {
    let now = now_ms.max(0);
    FsrsMemoryState {
        stability: 0.0,
        difficulty: DEFAULT_DIFFICULTY,
        elapsed_days: 0.0,
        scheduled_days: 0.0,
        reps: 0,
        lapses: 0,
        state: VocabCardState::New,
        due_at: now,
        last_reviewed_at: None,
    }
}

/// Pure FSRS-5 transition: `(previous state, rating, reviewed_at_ms) -> next state`.
///
/// Never reads the system clock and never returns a non-finite float.
pub fn schedule_fsrs5_review(
    prev: &FsrsMemoryState,
    rating: VocabReviewRating,
    reviewed_at_ms: i64,
) -> FsrsMemoryState {
    let w = FSRS5_DEFAULT_WEIGHTS;
    let grade = f64::from(rating.as_u8());
    let reviewed_at = reviewed_at_ms.max(0);

    let elapsed_days = match prev.last_reviewed_at.map(|ts| ts.max(0)) {
        Some(last) if reviewed_at > last => (reviewed_at - last) as f64 / DAY_MS_F,
        _ => 0.0,
    };
    let elapsed_days = clamp_days(elapsed_days);

    let previous_stability = clamp_stability(prev.stability);
    let previous_difficulty = clamp_difficulty(prev.difficulty);
    let easy_anchor_difficulty = initial_difficulty(&w, 4.0);
    let is_first_review = prev.reps == 0 || prev.state == VocabCardState::New;

    let stability: f64;
    let difficulty: f64;
    let mut lapses = prev.lapses;
    let state: VocabCardState;
    let scheduled_days: f64;

    if is_first_review {
        stability = clamp_stability(w[(rating.as_u8() - 1) as usize]);
        difficulty = initial_difficulty(&w, grade);
        match rating {
            VocabReviewRating::Again => {
                state = VocabCardState::Learning;
                scheduled_days = AGAIN_STEP_DAYS;
            }
            VocabReviewRating::Hard => {
                state = VocabCardState::Learning;
                scheduled_days = HARD_STEP_DAYS;
            }
            VocabReviewRating::Good | VocabReviewRating::Easy => {
                state = VocabCardState::Review;
                scheduled_days = interval_days(stability).max(MIN_REVIEW_DAYS);
            }
        }
    } else if matches!(
        prev.state,
        VocabCardState::Learning | VocabCardState::Relearning
    ) {
        // Short-term (same-session) learning steps.
        difficulty = next_difficulty(&w, previous_difficulty, grade, easy_anchor_difficulty);
        stability = clamp_stability(short_term_stability(&w, previous_stability, grade));
        match rating {
            VocabReviewRating::Again => {
                state = if prev.state == VocabCardState::Relearning {
                    VocabCardState::Relearning
                } else {
                    VocabCardState::Learning
                };
                scheduled_days = AGAIN_STEP_DAYS;
            }
            VocabReviewRating::Hard => {
                state = prev.state;
                scheduled_days = HARD_STEP_DAYS;
            }
            VocabReviewRating::Good | VocabReviewRating::Easy => {
                let good_days = interval_days(short_term_stability(&w, previous_stability, 3.0))
                    .max(MIN_REVIEW_DAYS);
                let easy_days = interval_days(short_term_stability(&w, previous_stability, 4.0))
                    .max(MIN_REVIEW_DAYS);
                state = VocabCardState::Review;
                scheduled_days = if rating == VocabReviewRating::Easy {
                    clamp_days(easy_days.max(good_days * ORDER_STEP))
                } else {
                    good_days
                };
            }
        }
    } else {
        // Long-term review / relearning: recall versus forget.
        let retrievability = retrievability(elapsed_days, previous_stability);
        difficulty = next_difficulty(&w, previous_difficulty, grade, easy_anchor_difficulty);
        match rating {
            VocabReviewRating::Again => {
                stability = clamp_stability(forget_stability(
                    &w,
                    previous_stability,
                    previous_difficulty,
                    retrievability,
                ));
                lapses = prev.lapses.saturating_add(1);
                state = VocabCardState::Relearning;
                scheduled_days = AGAIN_STEP_DAYS;
            }
            VocabReviewRating::Hard | VocabReviewRating::Good | VocabReviewRating::Easy => {
                let hard_stability = recall_stability(
                    &w,
                    previous_stability,
                    previous_difficulty,
                    retrievability,
                    2.0,
                );
                let good_stability = recall_stability(
                    &w,
                    previous_stability,
                    previous_difficulty,
                    retrievability,
                    3.0,
                );
                let easy_stability = recall_stability(
                    &w,
                    previous_stability,
                    previous_difficulty,
                    retrievability,
                    4.0,
                );
                let (hard_days, good_days, easy_days) = order_intervals(
                    interval_days(hard_stability).max(MIN_REVIEW_DAYS),
                    interval_days(good_stability).max(MIN_REVIEW_DAYS),
                    interval_days(easy_stability).max(MIN_REVIEW_DAYS),
                );
                state = VocabCardState::Review;
                match rating {
                    VocabReviewRating::Hard => {
                        stability = clamp_stability(hard_stability);
                        scheduled_days = hard_days;
                    }
                    VocabReviewRating::Good => {
                        stability = clamp_stability(good_stability);
                        scheduled_days = good_days;
                    }
                    _ => {
                        stability = clamp_stability(easy_stability);
                        scheduled_days = easy_days;
                    }
                }
            }
        }
    }

    let scheduled_days = round6(clamp_days(scheduled_days));
    FsrsMemoryState {
        stability: round6(clamp_stability(stability)),
        difficulty: round6(clamp_difficulty(difficulty)),
        elapsed_days: round6(elapsed_days),
        scheduled_days,
        reps: prev.reps.saturating_add(1),
        lapses,
        state,
        due_at: reviewed_at.saturating_add(days_to_ms(scheduled_days)),
        last_reviewed_at: Some(reviewed_at),
    }
}

/// Probability of recall after `elapsed_days` given a memory `stability`.
pub fn retrievability(elapsed_days: f64, stability: f64) -> f64 {
    let stability = clamp_stability(stability);
    let elapsed = clamp_days(elapsed_days);
    let raw = 1.0 + FSRS5_FACTOR * elapsed / stability;
    clamp_finite(raw.powf(FSRS5_DECAY), 0.0).clamp(0.0, 1.0)
}

/// Convert a stability value into a review interval in days at the target retention.
pub fn interval_days(stability: f64) -> f64 {
    let stability = clamp_stability(stability);
    let growth = FSRS5_DESIRED_RETENTION.powf(1.0 / FSRS5_DECAY) - 1.0;
    clamp_days((stability / FSRS5_FACTOR) * growth)
}

fn initial_difficulty(w: &[f64; 19], grade: f64) -> f64 {
    clamp_difficulty(w[4] - (w[5] * (grade - 1.0)).exp() + 1.0)
}

fn next_difficulty(w: &[f64; 19], previous: f64, grade: f64, easy_anchor: f64) -> f64 {
    let previous = clamp_difficulty(previous);
    let delta = -w[6] * (grade - 3.0);
    let raw = previous + delta;
    let reverted = w[7] * easy_anchor + (1.0 - w[7]) * raw;
    clamp_difficulty(reverted)
}

fn recall_stability(
    w: &[f64; 19],
    previous_stability: f64,
    previous_difficulty: f64,
    retrievability: f64,
    grade: f64,
) -> f64 {
    let stability = clamp_stability(previous_stability);
    let difficulty = clamp_difficulty(previous_difficulty);
    let retrievability = clamp_finite(retrievability, 0.0).clamp(0.0, 1.0);

    let hard_penalty = if (grade - 2.0).abs() < f64::EPSILON {
        w[15]
    } else {
        1.0
    };
    let easy_bonus = if (grade - 4.0).abs() < f64::EPSILON {
        w[16]
    } else {
        1.0
    };

    let growth = w[8].exp()
        * (11.0 - difficulty)
        * stability.powf(-w[9])
        * (((1.0 - retrievability) * w[10]).exp() - 1.0)
        * hard_penalty
        * easy_bonus;
    clamp_stability(stability * (1.0 + clamp_finite(growth, 0.0)))
}

fn forget_stability(
    w: &[f64; 19],
    previous_stability: f64,
    previous_difficulty: f64,
    retrievability: f64,
) -> f64 {
    let stability = clamp_stability(previous_stability);
    let difficulty = clamp_difficulty(previous_difficulty);
    let retrievability = clamp_finite(retrievability, 0.0).clamp(0.0, 1.0);

    let raw = w[11]
        * difficulty.powf(-w[12])
        * ((stability + 1.0).powf(w[13]) - 1.0)
        * ((1.0 - retrievability) * w[14]).exp();
    clamp_stability(raw)
}

fn short_term_stability(w: &[f64; 19], previous_stability: f64, grade: f64) -> f64 {
    let stability = clamp_stability(previous_stability);
    let raw = stability * (w[17] * (grade - 3.0 + w[18])).exp();
    clamp_stability(raw)
}

/// Guarantee `Again < Hard < Good < Easy` even when intervals saturate at one day.
fn order_intervals(hard: f64, good: f64, easy: f64) -> (f64, f64, f64) {
    let hard = clamp_days(hard.max(MIN_REVIEW_DAYS));
    let good = clamp_days(good.max(hard * ORDER_STEP));
    let easy = clamp_days(easy.max(good * ORDER_STEP));
    (hard, good, easy)
}

fn clamp_finite(value: f64, fallback: f64) -> f64 {
    if value.is_finite() {
        value
    } else {
        fallback
    }
}

fn clamp_stability(value: f64) -> f64 {
    clamp_finite(value, MIN_STABILITY).clamp(MIN_STABILITY, MAX_STABILITY)
}

fn clamp_difficulty(value: f64) -> f64 {
    clamp_finite(value, DEFAULT_DIFFICULTY).clamp(MIN_DIFFICULTY, MAX_DIFFICULTY)
}

fn clamp_days(value: f64) -> f64 {
    clamp_finite(value, 0.0).clamp(0.0, MAX_SCHEDULED_DAYS)
}

fn round6(value: f64) -> f64 {
    let rounded = (value * 1_000_000.0).round() / 1_000_000.0;
    clamp_finite(rounded, 0.0)
}

fn days_to_ms(days: f64) -> i64 {
    let ms = (clamp_days(days) * DAY_MS_F).round();
    let ms = clamp_finite(ms, 0.0);
    ms.clamp(0.0, (MAX_SCHEDULED_DAYS * DAY_MS_F).min(i64::MAX as f64)) as i64
}

// ---------------------------------------------------------------------------
// 3. Projection queries & review commits
// ---------------------------------------------------------------------------

const VOCAB_CARD_COLUMNS: &str = "id, word, normalized_lemma, phonetic, definition, translation, \
     document_id, chapter_index, block_index, sentence_index, context_sentence, source_title, \
     stability, difficulty, elapsed_days, scheduled_days, reps, lapses, card_state, due_at, \
     last_reviewed_at, created_at, meta_hlc, fsrs_hlc";

fn to_u32(value: i64) -> u32 {
    value.clamp(0, i64::from(u32::MAX)) as u32
}

fn row_to_vocab_card(row: &rusqlite::Row<'_>) -> rusqlite::Result<VocabCard> {
    let state: String = row.get(18)?;
    let meta_hlc: i64 = row.get(22)?;
    let fsrs_hlc: i64 = row.get(23)?;
    Ok(VocabCard {
        id: row.get(0)?,
        word: row.get(1)?,
        normalized_lemma: row.get(2)?,
        phonetic: row.get(3)?,
        definition: row.get(4)?,
        translation: row.get(5)?,
        document_id: row.get(6)?,
        chapter_index: to_u32(row.get(7)?),
        block_index: to_u32(row.get(8)?),
        sentence_index: to_u32(row.get(9)?),
        context_sentence: row.get(10)?,
        source_title: row.get(11)?,
        fsrs: FsrsMemoryState {
            stability: row.get(12)?,
            difficulty: row.get(13)?,
            elapsed_days: row.get(14)?,
            scheduled_days: row.get(15)?,
            reps: to_u32(row.get(16)?),
            lapses: to_u32(row.get(17)?),
            state: VocabCardState::parse(&state),
            due_at: row.get(19)?,
            last_reviewed_at: row.get(20)?,
        },
        created_at: row.get(21)?,
        updated_at: meta_hlc.max(fsrs_hlc),
    })
}

/// All vocabulary cards ordered by due date. `due_only_at_ms = Some(now)` restricts the result
/// to cards that are due at or before `now`.
pub fn list_vocab_cards(
    store: &UserStore,
    due_only_at_ms: Option<i64>,
) -> LumiResult<Vec<VocabCard>> {
    store.with_connection(|conn| {
        let sql = format!(
            "SELECT {VOCAB_CARD_COLUMNS} FROM vocab_cards
             WHERE (?1 IS NULL OR due_at <= ?1)
             ORDER BY due_at ASC, normalized_lemma ASC, id ASC
             LIMIT ?2"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(
            params![due_only_at_ms, MAX_VOCAB_CARDS as i64],
            row_to_vocab_card,
        )?;
        let mut cards = Vec::new();
        for row in rows {
            cards.push(row?);
        }
        Ok(cards)
    })
}

/// One vocabulary card by id, if it exists in the projection.
pub fn get_vocab_card(store: &UserStore, card_id: &str) -> LumiResult<Option<VocabCard>> {
    let sql = format!("SELECT {VOCAB_CARD_COLUMNS} FROM vocab_cards WHERE id = ?1");
    store.with_connection(|conn| {
        let found = conn
            .query_row(&sql, params![card_id], row_to_vocab_card)
            .optional()?;
        Ok(found)
    })
}

/// Aggregate counters for the vocabulary dashboard.
pub fn get_vocab_stats(store: &UserStore, now_ms: i64) -> LumiResult<VocabStatsSnapshot> {
    store.with_connection(|conn| {
        let total_cards: i64 =
            conn.query_row("SELECT COUNT(*) FROM vocab_cards", [], |row| row.get(0))?;
        let due_now: i64 = conn.query_row(
            "SELECT COUNT(*) FROM vocab_cards WHERE due_at <= ?1",
            params![now_ms],
            |row| row.get(0),
        )?;
        let total_reviews: i64 =
            conn.query_row("SELECT COUNT(*) FROM vocab_reviews", [], |row| row.get(0))?;

        let mut stmt =
            conn.prepare("SELECT card_state, COUNT(*) FROM vocab_cards GROUP BY card_state")?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?;
        let mut new_count = 0usize;
        let mut learning_count = 0usize;
        let mut review_count = 0usize;
        let mut relearning_count = 0usize;
        for row in rows {
            let (state, count) = row?;
            let count = count.max(0) as usize;
            match VocabCardState::parse(&state) {
                VocabCardState::New => new_count += count,
                VocabCardState::Learning => learning_count += count,
                VocabCardState::Review => review_count += count,
                VocabCardState::Relearning => relearning_count += count,
            }
        }

        Ok(VocabStatsSnapshot {
            total_cards: total_cards.max(0) as usize,
            due_now: due_now.max(0) as usize,
            new_count,
            learning_count,
            review_count,
            relearning_count,
            total_reviews: total_reviews.max(0) as usize,
        })
    })
}

// ---------------------------------------------------------------------------
// 4. Command builders
// ---------------------------------------------------------------------------

/// Everything needed to mint (or refresh) a vocabulary card for a looked-up word.
#[derive(Debug, Clone)]
pub struct UpsertVocabCardInput<'a> {
    pub word: &'a str,
    pub lang: &'a str,
    pub phonetic: Option<&'a str>,
    pub definition: &'a str,
    pub translation: Option<&'a str>,
    pub document_id: Option<&'a str>,
    pub chapter_index: u32,
    pub block_index: u32,
    pub sentence_index: u32,
    pub context_sentence: &'a str,
    pub source_title: Option<&'a str>,
    pub now_ms: i64,
}

fn plain_required(raw: &str, cap: usize) -> String {
    let plain = crate::dictionary::strip_html_to_plain_definition(raw);
    plain
        .chars()
        .take(cap)
        .collect::<String>()
        .trim()
        .to_string()
}

fn plain_optional(raw: Option<&str>, cap: usize) -> Option<String> {
    let value = raw?;
    let plain = plain_required(value, cap);
    if plain.is_empty() {
        None
    } else {
        Some(plain)
    }
}

/// Build a deterministic [`DomainCommand::UpsertVocabCard`] (pure, never fails).
pub fn build_upsert_vocab_command(input: &UpsertVocabCardInput<'_>) -> DomainCommand {
    let lemma = normalize_vocab_lemma(input.word);
    DomainCommand::UpsertVocabCard {
        id: deterministic_vocab_card_id(&lemma, input.lang),
        word: plain_required(input.word, 128),
        normalized_lemma: lemma,
        phonetic: plain_optional(input.phonetic, 128),
        definition: plain_required(input.definition, 2048),
        translation: plain_optional(input.translation, 2048),
        document_id: plain_optional(input.document_id, 256),
        chapter_index: input.chapter_index,
        block_index: input.block_index,
        sentence_index: input.sentence_index,
        context_sentence: plain_required(input.context_sentence, MAX_CONTEXT_CHARS),
        source_title: plain_optional(input.source_title, 512),
        fsrs: initial_fsrs_state(input.now_ms),
    }
}

/// Validating variant of [`build_upsert_vocab_command`] for user-facing API boundaries.
pub fn try_build_upsert_vocab_command(
    input: &UpsertVocabCardInput<'_>,
) -> LumiResult<DomainCommand> {
    if input.word.trim().is_empty() {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Vocabulary word must not be empty",
        ));
    }
    if normalize_vocab_lemma(input.word).is_empty() {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Vocabulary word must contain at least one letter or digit",
        ));
    }
    if input.definition.trim().is_empty() {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Vocabulary definition must not be empty",
        ));
    }
    if input.context_sentence.chars().count() > MAX_CONTEXT_CHARS {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            format!("Vocabulary context sentence exceeds {MAX_CONTEXT_CHARS} characters"),
        ));
    }
    if input.now_ms < 0 {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Vocabulary card timestamp must not be negative",
        ));
    }
    Ok(build_upsert_vocab_command(input))
}

// ---------------------------------------------------------------------------
// 5. Review commit
// ---------------------------------------------------------------------------

/// Load a card, compute its next FSRS snapshot purely, append `RecordVocabReview`, and return
/// the updated card together with the committed review record and the new `head_seq`.
pub fn commit_vocab_review(
    store: &UserStore,
    req: &ReviewVocabCardRequest,
) -> LumiResult<ReviewVocabCardResponse> {
    let card_id = req.card_id.trim();
    if card_id.is_empty() {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Vocabulary card id must not be empty",
        ));
    }

    let card = get_vocab_card(store, card_id)?.ok_or_else(|| {
        LumiError::new(
            ErrorCode::NotFound,
            format!("Vocabulary card not found: {card_id}"),
        )
    })?;

    let reviewed_at = req.now_ms.unwrap_or_else(crate::db::now_ms).max(0);
    let next_fsrs = schedule_fsrs5_review(&card.fsrs, req.rating, reviewed_at);

    let review = VocabReviewRecord {
        id: Uuid::now_v7().to_string(),
        card_id: card.id.clone(),
        rating: req.rating,
        reviewed_at,
        scheduled_days: next_fsrs.scheduled_days,
        next_due_at: next_fsrs.due_at,
        stability: next_fsrs.stability,
        difficulty: next_fsrs.difficulty,
    };

    let command = DomainCommand::RecordVocabReview {
        review_id: review.id.clone(),
        card_id: card.id.clone(),
        rating: req.rating,
        reviewed_at,
        next_fsrs: next_fsrs.clone(),
    };
    let committed = store.commit_events(EventActor::User, std::slice::from_ref(&command))?;

    let fallback = VocabCard {
        fsrs: next_fsrs,
        updated_at: reviewed_at,
        ..card.clone()
    };
    let updated = get_vocab_card(store, &card.id)?.unwrap_or(fallback);

    Ok(ReviewVocabCardResponse {
        card: updated,
        review,
        head_seq: committed.head_seq,
    })
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use tempfile::tempdir;

    use super::*;

    const NOW: i64 = 1_700_000_000_000;

    fn review_state_card() -> FsrsMemoryState {
        let new_card = initial_fsrs_state(NOW);
        let graduated = schedule_fsrs5_review(&new_card, VocabReviewRating::Good, NOW);
        assert_eq!(graduated.state, VocabCardState::Review);
        graduated
    }

    #[test]
    fn deterministic_card_ids_are_stable_and_versioned() {
        let a = deterministic_vocab_card_id("Orchestrate", "EN");
        let b = deterministic_vocab_card_id("  orchestrate  ", " en ");
        assert_eq!(a, b);
        assert!(a.starts_with(VOCAB_CARD_ID_PREFIX));

        let body = a.trim_start_matches(VOCAB_CARD_ID_PREFIX);
        let parts: Vec<&str> = body.split('-').collect();
        assert_eq!(parts.len(), 5);
        assert_eq!(parts[0].len(), 8);
        assert_eq!(parts[4].len(), 12);
        assert_eq!(parts[2].chars().next().unwrap(), '8');
        assert!(matches!(
            parts[3].chars().next().unwrap(),
            '8' | '9' | 'a' | 'b'
        ));

        assert_ne!(a, deterministic_vocab_card_id("orchestrate", "fr"));
        assert_ne!(a, deterministic_vocab_card_id("algorithm", "en"));
        for _ in 0..5 {
            assert_eq!(
                deterministic_vocab_card_id("consensus", "en"),
                deterministic_vocab_card_id("consensus", "en")
            );
        }
    }

    #[test]
    fn initial_state_is_a_due_new_card() {
        let state = initial_fsrs_state(NOW);
        assert_eq!(state.state, VocabCardState::New);
        assert_eq!(state.stability, 0.0);
        assert_eq!(state.difficulty, 5.0);
        assert_eq!(state.elapsed_days, 0.0);
        assert_eq!(state.scheduled_days, 0.0);
        assert_eq!(state.reps, 0);
        assert_eq!(state.lapses, 0);
        assert_eq!(state.due_at, NOW);
        assert_eq!(state.last_reviewed_at, None);
    }

    #[test]
    fn first_review_is_strictly_monotonic_across_ratings() {
        let new_card = initial_fsrs_state(NOW);
        let again = schedule_fsrs5_review(&new_card, VocabReviewRating::Again, NOW);
        let hard = schedule_fsrs5_review(&new_card, VocabReviewRating::Hard, NOW);
        let good = schedule_fsrs5_review(&new_card, VocabReviewRating::Good, NOW);
        let easy = schedule_fsrs5_review(&new_card, VocabReviewRating::Easy, NOW);

        assert!(again.due_at < hard.due_at);
        assert!(hard.due_at < good.due_at);
        assert!(good.due_at < easy.due_at);
        assert_eq!(again.state, VocabCardState::Learning);
        assert_eq!(hard.state, VocabCardState::Learning);
        assert_eq!(good.state, VocabCardState::Review);
        assert_eq!(easy.state, VocabCardState::Review);
        assert!(again.scheduled_days < 1.0);
        assert!(hard.scheduled_days < 1.0);
        assert!(good.scheduled_days >= 1.0);
        assert!(easy.scheduled_days > good.scheduled_days);
        assert_eq!(again.reps, 1);
    }

    #[test]
    fn review_state_is_strictly_monotonic_and_counts_lapses() {
        let card = review_state_card();
        let reviewed_at = NOW + 3 * DAY_MS;

        let again = schedule_fsrs5_review(&card, VocabReviewRating::Again, reviewed_at);
        let hard = schedule_fsrs5_review(&card, VocabReviewRating::Hard, reviewed_at);
        let good = schedule_fsrs5_review(&card, VocabReviewRating::Good, reviewed_at);
        let easy = schedule_fsrs5_review(&card, VocabReviewRating::Easy, reviewed_at);

        assert!(again.due_at < hard.due_at);
        assert!(hard.due_at < good.due_at);
        assert!(good.due_at < easy.due_at);

        assert_eq!(again.state, VocabCardState::Relearning);
        assert_eq!(again.lapses, card.lapses + 1);
        let again_delay = again.due_at - reviewed_at;
        assert!(again_delay > 0);
        assert!(again_delay <= 5 * 60 * 1_000);

        assert_eq!(hard.state, VocabCardState::Review);
        assert_eq!(hard.lapses, card.lapses);
        assert_eq!(good.lapses, card.lapses);
        assert_eq!(easy.lapses, card.lapses);

        assert!(again.difficulty > hard.difficulty);
        assert!(hard.difficulty > good.difficulty);
        assert!(good.difficulty > easy.difficulty);
    }

    #[test]
    fn learning_steps_stay_monotonic() {
        let new_card = initial_fsrs_state(NOW);
        let learning = schedule_fsrs5_review(&new_card, VocabReviewRating::Again, NOW);
        assert_eq!(learning.state, VocabCardState::Learning);

        let later = NOW + 5 * 60 * 1_000;
        let again = schedule_fsrs5_review(&learning, VocabReviewRating::Again, later);
        let hard = schedule_fsrs5_review(&learning, VocabReviewRating::Hard, later);
        let good = schedule_fsrs5_review(&learning, VocabReviewRating::Good, later);
        let easy = schedule_fsrs5_review(&learning, VocabReviewRating::Easy, later);

        assert!(again.due_at < hard.due_at);
        assert!(hard.due_at < good.due_at);
        assert!(good.due_at < easy.due_at);
        assert_eq!(again.state, VocabCardState::Learning);
        assert_eq!(hard.state, VocabCardState::Learning);
        assert_eq!(good.state, VocabCardState::Review);
        assert_eq!(easy.state, VocabCardState::Review);
        assert_eq!(again.lapses, 0);
    }

    #[test]
    fn hundred_reviews_stay_finite_and_bounded() {
        let ratings = [
            VocabReviewRating::Again,
            VocabReviewRating::Hard,
            VocabReviewRating::Good,
            VocabReviewRating::Easy,
        ];
        let mut state = initial_fsrs_state(NOW);
        let mut reviewed_at = NOW;

        for index in 0..100u32 {
            let rating = ratings[(index as usize) % ratings.len()];
            let wait = state.due_at.saturating_sub(reviewed_at).max(DAY_MS);
            reviewed_at = reviewed_at.saturating_add(wait);
            let next = schedule_fsrs5_review(&state, rating, reviewed_at);

            assert!(next.stability.is_finite());
            assert!(next.difficulty.is_finite());
            assert!(next.elapsed_days.is_finite());
            assert!(next.scheduled_days.is_finite());
            assert!((MIN_STABILITY..=MAX_STABILITY).contains(&next.stability));
            assert!((MIN_DIFFICULTY..=MAX_DIFFICULTY).contains(&next.difficulty));
            assert!((0.0..=MAX_SCHEDULED_DAYS).contains(&next.scheduled_days));
            assert!((0.0..=MAX_SCHEDULED_DAYS).contains(&next.elapsed_days));
            assert!(next.due_at >= reviewed_at);
            assert_eq!(next.reps, index + 1);
            assert_eq!(next.last_reviewed_at, Some(reviewed_at));

            state = next;
        }
    }

    #[test]
    fn extreme_inputs_are_clamped() {
        let mut state = initial_fsrs_state(NOW);
        state.stability = f64::NAN;
        state.difficulty = f64::INFINITY;
        state.reps = 3;
        state.state = VocabCardState::Review;
        state.last_reviewed_at = Some(NOW);

        let next = schedule_fsrs5_review(&state, VocabReviewRating::Good, NOW);
        assert!(next.stability.is_finite());
        assert!(next.difficulty.is_finite());
        assert!(next.scheduled_days.is_finite());

        let mut negative_clock = initial_fsrs_state(NOW);
        negative_clock.last_reviewed_at = Some(i64::MIN);
        let next = schedule_fsrs5_review(&negative_clock, VocabReviewRating::Again, i64::MIN);
        assert!(next.due_at >= 0);
        assert!(next.elapsed_days.is_finite());
    }

    #[test]
    fn retrievability_and_interval_round_trip() {
        assert!((retrievability(0.0, 10.0) - 1.0).abs() < 1e-12);
        assert!(retrievability(10.0, 10.0) < 1.0);
        let interval = interval_days(10.0);
        assert!((interval - 10.0).abs() < 0.01);
        assert!(interval_days(f64::NAN).is_finite());
    }

    fn seed_card(store: &UserStore, card: &VocabCard) {
        store
            .with_immediate_tx(|tx| {
                tx.execute(
                    "INSERT INTO vocab_cards
                        (id, word, normalized_lemma, phonetic, definition, translation,
                         document_id, chapter_index, block_index, sentence_index,
                         context_sentence, source_title, stability, difficulty, elapsed_days,
                         scheduled_days, reps, lapses, card_state, due_at, last_reviewed_at,
                         created_at, meta_hlc, meta_event_id, fsrs_hlc, fsrs_event_id)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14,
                             ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26)",
                    params![
                        card.id,
                        card.word,
                        card.normalized_lemma,
                        card.phonetic,
                        card.definition,
                        card.translation,
                        card.document_id,
                        i64::from(card.chapter_index),
                        i64::from(card.block_index),
                        i64::from(card.sentence_index),
                        card.context_sentence,
                        card.source_title,
                        card.fsrs.stability,
                        card.fsrs.difficulty,
                        card.fsrs.elapsed_days,
                        card.fsrs.scheduled_days,
                        i64::from(card.fsrs.reps),
                        i64::from(card.fsrs.lapses),
                        card.fsrs.state.as_str(),
                        card.fsrs.due_at,
                        card.fsrs.last_reviewed_at,
                        card.created_at,
                        card.created_at,
                        "",
                        card.created_at,
                        "",
                    ],
                )?;
                Ok(())
            })
            .unwrap();
    }

    fn consensus_card() -> VocabCard {
        VocabCard {
            id: deterministic_vocab_card_id("consensus", "en"),
            word: "consensus".into(),
            normalized_lemma: "consensus".into(),
            phonetic: Some("/kənˈsensəs/".into()),
            definition: "general agreement".into(),
            translation: Some("共识".into()),
            document_id: Some("doc_1".into()),
            chapter_index: 0,
            block_index: 0,
            sentence_index: 0,
            context_sentence: "The cluster reached consensus.".into(),
            source_title: Some("Distributed Systems".into()),
            fsrs: initial_fsrs_state(NOW),
            created_at: NOW,
            updated_at: NOW,
        }
    }

    #[test]
    fn upsert_command_is_deterministic_and_sanitized() {
        let input = UpsertVocabCardInput {
            word: " Orchestrate ",
            lang: "en",
            phonetic: Some("/ˈɔːrkɪstreɪt/"),
            definition: "<b>arrange</b> parts",
            translation: Some("编排"),
            document_id: Some("doc_1"),
            chapter_index: 2,
            block_index: 5,
            sentence_index: 1,
            context_sentence: "They <i>orchestrate</i> the pipeline.",
            source_title: Some("Rust Weekly"),
            now_ms: NOW,
        };
        let command = build_upsert_vocab_command(&input);
        match &command {
            DomainCommand::UpsertVocabCard {
                id,
                word,
                normalized_lemma,
                definition,
                context_sentence,
                fsrs,
                ..
            } => {
                assert_eq!(id, &deterministic_vocab_card_id("orchestrate", "en"));
                assert_eq!(word, "Orchestrate");
                assert_eq!(normalized_lemma, "orchestrate");
                assert_eq!(definition, "arrange parts");
                assert_eq!(context_sentence, "They orchestrate the pipeline.");
                assert_eq!(fsrs.state, VocabCardState::New);
                assert_eq!(fsrs.due_at, NOW);
            }
            other => panic!("unexpected command: {other:?}"),
        }
        assert_eq!(
            serde_json::to_string(&command).unwrap(),
            serde_json::to_string(&build_upsert_vocab_command(&input)).unwrap()
        );

        let empty = UpsertVocabCardInput {
            word: "   ",
            ..input.clone()
        };
        assert_eq!(
            try_build_upsert_vocab_command(&empty).unwrap_err().code(),
            ErrorCode::ValidationFailed
        );
        assert!(try_build_upsert_vocab_command(&input).is_ok());
    }

    #[test]
    fn review_commit_updates_card_stats_and_review_log() {
        let dir = tempdir().unwrap();
        let store = UserStore::open_empty(dir.path().join("user.sqlite")).unwrap();

        let card = consensus_card();
        seed_card(&store, &card);

        let cards = list_vocab_cards(&store, None).unwrap();
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].id, card.id);
        assert_eq!(cards[0].fsrs.state, VocabCardState::New);
        assert_eq!(cards[0].context_sentence, "The cluster reached consensus.");
        assert!(list_vocab_cards(&store, Some(NOW - 1)).unwrap().is_empty());
        assert_eq!(list_vocab_cards(&store, Some(NOW)).unwrap().len(), 1);

        let stats = get_vocab_stats(&store, NOW).unwrap();
        assert_eq!(stats.total_cards, 1);
        assert_eq!(stats.due_now, 1);
        assert_eq!(stats.new_count, 1);
        assert_eq!(stats.total_reviews, 0);

        let response = commit_vocab_review(
            &store,
            &ReviewVocabCardRequest {
                card_id: card.id.clone(),
                rating: VocabReviewRating::Good,
                now_ms: Some(NOW),
            },
        )
        .unwrap();
        assert!(response.head_seq > 0);
        assert_eq!(response.card.id, card.id);
        assert_eq!(response.review.card_id, card.id);
        assert_eq!(response.review.rating, VocabReviewRating::Good);
        assert_eq!(response.review.reviewed_at, NOW);
        assert!(response.review.scheduled_days >= 1.0);
        assert_eq!(response.card.fsrs.reps, 1);
        assert_eq!(response.card.fsrs.state, VocabCardState::Review);
        assert_eq!(
            response.card.fsrs.scheduled_days,
            response.review.scheduled_days
        );
        assert_eq!(response.card.fsrs.due_at, response.review.next_due_at);

        let missing = commit_vocab_review(
            &store,
            &ReviewVocabCardRequest {
                card_id: "vc_missing".into(),
                rating: VocabReviewRating::Good,
                now_ms: Some(NOW),
            },
        )
        .unwrap_err();
        assert_eq!(missing.code(), ErrorCode::NotFound);
    }
}
