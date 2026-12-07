use crate::models::DocumentCoordinates;

/// Builds a deterministic `chapter -> block -> sentence` byte-character offset table
/// over normalized plain text so highlights, reading progress, sentence-by-sentence focus,
/// and future reading agents share one coordinate space.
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
}
