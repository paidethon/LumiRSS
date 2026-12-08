use sha2::{Digest, Sha256};

use crate::models::DocumentCoordinates;

pub const COORD_ALGO_VERSION: u32 = 1;

/// Computes the deterministic lowercase SHA-256 hex digest of a chapter's normalized `plain_text`.
pub fn chapter_content_sha256(plain_text: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(plain_text.as_bytes());
    hex::encode(hasher.finalize())
}

/// Extracts the normalized plain-text slice of `block_index` using `DocumentCoordinates::block_offsets`
/// over Unicode Scalar Values (`plain_text.chars()`), trimming trailing whitespace/newlines.
pub fn block_text(
    plain_text: &str,
    coords: &DocumentCoordinates,
    block_index: u32,
) -> Option<String> {
    let idx = block_index as usize;
    let &start = coords.block_offsets.get(idx)?;
    let chars: Vec<char> = plain_text.chars().collect();
    if chars.is_empty() {
        return if idx == 0 { Some(String::new()) } else { None };
    }
    let start_usize = (start as usize).min(chars.len());
    let end_usize = coords
        .block_offsets
        .get(idx + 1)
        .map(|&next| (next as usize).min(chars.len()))
        .unwrap_or(chars.len());
    if start_usize > end_usize {
        return None;
    }
    let raw_slice: String = chars[start_usize..end_usize].iter().collect();
    Some(raw_slice.trim_end().to_string())
}

/// Computes the deterministic lowercase SHA-256 hex digest of a single right-trimmed block slice.
pub fn block_sha256(block_plain: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(block_plain.trim_end().as_bytes());
    hex::encode(hasher.finalize())
}

/// Deterministically normalizes plain text BEFORE persisting into `DomainCommand` payloads so that
/// Rust (`plain_text.chars()`) and JavaScript (`Array.from(plainText)`) always share identical
/// Unicode Scalar Value (code-point) offsets across live ingestion, `rebuild_projections()`, and sync.
///
/// Preserves U+200D (ZWJ for multi-codepoint Emoji) and U+200C (ZWNJ for complex scripts),
/// while stripping U+200B / U+2060 / U+FEFF / U+00AD formatting noise and normalizing `\r\n` -> `\n`.
pub fn normalize_plain_text(raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }

    let mut cleaned = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    let _ = chars.next();
                }
                cleaned.push('\n');
            }
            '\u{00A0}' | '\t' => cleaned.push(' '),
            '\u{200B}' | '\u{2060}' | '\u{FEFF}' | '\u{00AD}' => {}
            c if c.is_control() && c != '\n' => {}
            other => cleaned.push(other),
        }
    }

    let mut blocks: Vec<String> = Vec::new();
    for raw_line in cleaned.split('\n') {
        let mut line_buf = String::new();
        let mut prev_space = false;
        for ch in raw_line.trim().chars() {
            if ch.is_whitespace() {
                if !prev_space {
                    line_buf.push(' ');
                    prev_space = true;
                }
            } else {
                line_buf.push(ch);
                prev_space = false;
            }
        }
        if !line_buf.is_empty() {
            blocks.push(line_buf);
        }
    }

    blocks.join("\n\n")
}

/// Builds a deterministic `chapter -> block -> sentence` Unicode scalar value (code-point)
/// offset table over normalized plain text so highlights, reading progress, sentence-by-sentence
/// focus, and future reading agents share one coordinate space.
pub fn build_coordinates(chapter_index: u32, plain_text: &str) -> DocumentCoordinates {
    let mut block_offsets = Vec::new();
    let mut sentence_offsets = Vec::new();

    if plain_text.trim().is_empty() {
        block_offsets.push(0);
        sentence_offsets.push(0);
        return DocumentCoordinates {
            chapter_index,
            block_offsets,
            sentence_offsets,
        };
    }

    let chars: Vec<char> = plain_text.chars().collect();
    let len = chars.len();
    let mut idx = 0usize;

    while idx < len {
        while idx < len && chars[idx].is_whitespace() {
            idx += 1;
        }
        if idx >= len {
            break;
        }

        block_offsets.push(idx as u32);
        let mut block_end = idx;
        while block_end < len {
            if chars[block_end] == '\n' {
                break;
            }
            block_end += 1;
        }

        let mut sent_start = idx;
        let mut cursor = idx;
        while cursor < block_end {
            while sent_start < block_end && chars[sent_start].is_whitespace() {
                sent_start += 1;
            }
            if sent_start >= block_end {
                break;
            }
            sentence_offsets.push(sent_start as u32);

            cursor = sent_start;
            while cursor < block_end {
                let ch = chars[cursor];
                cursor += 1;
                if matches!(ch, '。' | '！' | '？' | '!' | '?' | ';' | '；')
                    || (ch == '.' && (cursor == block_end || chars[cursor].is_whitespace()))
                {
                    break;
                }
            }
            sent_start = cursor;
        }

        idx = block_end + 1;
    }

    if block_offsets.is_empty() {
        block_offsets.push(0);
    }
    if sentence_offsets.is_empty() {
        sentence_offsets.push(0);
    }

    DocumentCoordinates {
        chapter_index,
        block_offsets,
        sentence_offsets,
    }
}

/// Deterministically re-anchors an annotation's `quote_text` onto updated `plain_text` and
/// `DocumentCoordinates` (e.g., when Readability upgrades a teaser summary into full article text).
/// Returns `(start_block, start_sentence, end_block, end_sentence)` in 0-based indices if matched.
pub fn reanchor_quote_coordinates(
    plain_text: &str,
    coords: &DocumentCoordinates,
    quote_text: &str,
) -> Option<(u32, u32, u32, u32)> {
    let normalized_quote = normalize_plain_text(quote_text);
    let needle = normalized_quote.trim();
    if needle.is_empty() || plain_text.is_empty() {
        return None;
    }

    let byte_start = plain_text.find(needle)?;
    let start_char = plain_text[..byte_start].chars().count() as u32;
    let quote_chars = needle.chars().count() as u32;
    let end_char = start_char + quote_chars.saturating_sub(1);

    let map_offset = |offsets: &[u32], target: u32| -> u32 {
        if offsets.is_empty() {
            return 0;
        }
        let pos = offsets.partition_point(|&off| off <= target);
        pos.saturating_sub(1) as u32
    };

    let start_block = map_offset(&coords.block_offsets, start_char);
    let start_sentence = map_offset(&coords.sentence_offsets, start_char);
    let end_block = map_offset(&coords.block_offsets, end_char);
    let end_sentence = map_offset(&coords.sentence_offsets, end_char);

    Some((start_block, start_sentence, end_block, end_sentence))
}

/// Deterministically re-anchors `quote_text` onto normalized `plain_text` and `DocumentCoordinates`,
/// returning `(start_block, start_sentence, end_block, end_sentence, char_start, char_end_exclusive)`
/// where `char_end_exclusive = char_start + quote_chars` (0-based half-open `[char_start, char_end)`).
pub fn reanchor_quote_exclusive(
    plain_text: &str,
    coords: &DocumentCoordinates,
    quote_text: &str,
) -> Option<(u32, u32, u32, u32, u32, u32)> {
    let normalized_quote = normalize_plain_text(quote_text);
    let needle = normalized_quote.trim();
    if needle.is_empty() || plain_text.is_empty() {
        return None;
    }

    let byte_start = plain_text.find(needle)?;
    let start_char = plain_text[..byte_start].chars().count() as u32;
    let quote_chars = needle.chars().count() as u32;
    if quote_chars == 0 {
        return None;
    }
    let end_char_exclusive = start_char.checked_add(quote_chars)?;
    let end_char_inclusive = end_char_exclusive.saturating_sub(1);

    let map_offset = |offsets: &[u32], target: u32| -> u32 {
        if offsets.is_empty() {
            return 0;
        }
        let pos = offsets.partition_point(|&off| off <= target);
        pos.saturating_sub(1) as u32
    };

    let start_block = map_offset(&coords.block_offsets, start_char);
    let start_sentence = map_offset(&coords.sentence_offsets, start_char);
    let end_block = map_offset(&coords.block_offsets, end_char_inclusive);
    let end_sentence = map_offset(&coords.sentence_offsets, end_char_inclusive);

    Some((
        start_block,
        start_sentence,
        end_block,
        end_sentence,
        start_char,
        end_char_exclusive,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_block_and_sentence_offsets_for_bilingual_text() {
        let sample =
            "第一段第一句。第一段第二句！\n\nSecond block first sentence. Second sentence?";
        let coords = build_coordinates(0, sample);
        assert_eq!(coords.block_offsets.len(), 2);
        assert_eq!(coords.sentence_offsets.len(), 4);
        assert_eq!(coords.block_offsets[0], 0);
        assert!(coords.sentence_offsets[1] > coords.sentence_offsets[0]);
    }

    #[test]
    fn normalizes_crlf_nbsp_and_preserves_emoji_zwj_codepoints() {
        let dirty = "\u{FEFF}👨‍👩‍👧‍👦 家庭表情句。\r\n\r\n第二段\u{00A0}不换行\u{200B}空格！";
        let norm = normalize_plain_text(dirty);
        assert!(!norm.contains('\r'));
        assert!(!norm.contains('\u{FEFF}'));
        assert!(!norm.contains('\u{200B}'));
        assert!(norm.contains('\u{200D}'), "ZWJ must be preserved");
        let coords = build_coordinates(0, &norm);
        assert_eq!(coords.block_offsets.len(), 2);
        assert_eq!(coords.sentence_offsets.len(), 2);

        // Verify re-anchoring finds the second sentence accurately after prepending an intro paragraph
        let expanded = format!("导语第一句。导语第二句。\n\n{norm}");
        let expanded_coords = build_coordinates(0, &expanded);
        let anchored =
            reanchor_quote_coordinates(&expanded, &expanded_coords, "第二段 不换行空格！").unwrap();
        assert_eq!(anchored, (2, 3, 2, 3));

        let b0 = block_text(&expanded, &expanded_coords, 0).unwrap();
        assert_eq!(b0, "导语第一句。导语第二句。");
        let b2 = block_text(&expanded, &expanded_coords, 2).unwrap();
        assert_eq!(b2, "第二段 不换行空格！");
        assert_eq!(chapter_content_sha256(&expanded).len(), 64);
        assert_ne!(block_sha256(&b0), block_sha256(&b2));
    }
}
