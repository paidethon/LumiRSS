//! Revision-bound spoiler-fence anchor (`FenceAnchor`) and visible prefix calculation `Φ(C)`.

use sha2::{Digest, Sha256};

use crate::error::{ErrorCode, LumiError, LumiResult};
use crate::models::{AnchorState, DocumentCoordinates, FenceStrictness, FencedSpan, ReadingCursor};

/// Immutable, validated spoiler-fence anchor for a single document revision.
/// All fields are private so callers cannot forge or relax fence boundaries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FenceAnchor {
    document_id: String,
    revision_id: String,
    state: AnchorState,
    strictness: FenceStrictness,
    cursor_chapter: u32,
    cursor_block: u32,
    cursor_sentence: u32,
    cursor_char_limit: u32,
    ref_footnote_chapters: Vec<u32>,
    fingerprint: String,
}

impl FenceAnchor {
    pub(crate) fn zero_visible(
        document_id: String,
        revision_id: String,
        state: AnchorState,
        strictness: FenceStrictness,
    ) -> Self {
        let safe_state = match state {
            AnchorState::NoCursor => AnchorState::NoCursor,
            AnchorState::InvalidCursor | AnchorState::Ready => AnchorState::InvalidCursor,
        };
        let fingerprint = compute_fingerprint(
            &document_id,
            &revision_id,
            safe_state,
            strictness,
            0,
            0,
            0,
            0,
            &[],
        );
        Self {
            document_id,
            revision_id,
            state: safe_state,
            strictness,
            cursor_chapter: 0,
            cursor_block: 0,
            cursor_sentence: 0,
            cursor_char_limit: 0,
            ref_footnote_chapters: Vec::new(),
            fingerprint,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn ready(
        document_id: String,
        revision_id: String,
        strictness: FenceStrictness,
        cursor_chapter: u32,
        cursor_block: u32,
        cursor_sentence: u32,
        cursor_char_limit: u32,
        mut ref_footnote_chapters: Vec<u32>,
    ) -> Self {
        ref_footnote_chapters.sort_unstable();
        ref_footnote_chapters.dedup();
        let fingerprint = compute_fingerprint(
            &document_id,
            &revision_id,
            AnchorState::Ready,
            strictness,
            cursor_chapter,
            cursor_block,
            cursor_sentence,
            cursor_char_limit,
            &ref_footnote_chapters,
        );
        Self {
            document_id,
            revision_id,
            state: AnchorState::Ready,
            strictness,
            cursor_chapter,
            cursor_block,
            cursor_sentence,
            cursor_char_limit,
            ref_footnote_chapters,
            fingerprint,
        }
    }

    pub fn document_id(&self) -> &str {
        &self.document_id
    }

    pub fn revision_id(&self) -> &str {
        &self.revision_id
    }

    pub fn state(&self) -> AnchorState {
        self.state
    }

    /// True if and only if `self.state == AnchorState::Ready`.
    pub fn is_enabled(&self) -> bool {
        self.state == AnchorState::Ready
    }

    pub fn strictness(&self) -> FenceStrictness {
        self.strictness
    }

    pub fn cursor_chapter(&self) -> u32 {
        self.cursor_chapter
    }

    pub fn cursor_block(&self) -> u32 {
        self.cursor_block
    }

    pub fn cursor_sentence(&self) -> u32 {
        self.cursor_sentence
    }

    pub fn cursor_char_limit(&self) -> u32 {
        self.cursor_char_limit
    }

    pub fn ref_footnote_chapters(&self) -> &[u32] {
        &self.ref_footnote_chapters
    }

    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// Returns true iff a half-open `[char_start, char_end_exclusive)` position in
    /// `(chapter_index, is_nonlinear)` is strictly within this fence anchor.
    pub fn allows_position(
        &self,
        chapter_index: u32,
        is_nonlinear: bool,
        char_end_exclusive: u32,
        include_footnotes: bool,
    ) -> bool {
        if !self.is_enabled() {
            return false;
        }
        if is_nonlinear {
            return include_footnotes
                && self
                    .ref_footnote_chapters
                    .binary_search(&chapter_index)
                    .is_ok();
        }
        if chapter_index < self.cursor_chapter {
            true
        } else if chapter_index == self.cursor_chapter {
            char_end_exclusive <= self.cursor_char_limit
        } else {
            false
        }
    }

    /// Post-query defense-in-depth invariant check verifying a retrieved span never crosses
    /// the resolved fence boundary.
    pub(crate) fn assert_fence_invariant(
        &self,
        span: &FencedSpan,
        is_nonlinear: bool,
        include_footnotes: bool,
    ) -> LumiResult<()> {
        if !self.is_enabled()
            || span.document_id != self.document_id
            || span.revision_id != self.revision_id
            || span.char_start > span.char_end
            || !self.allows_position(
                span.chapter_index,
                is_nonlinear,
                span.char_end,
                include_footnotes,
            )
        {
            return Err(LumiError::new(
                ErrorCode::SpoilerFenceViolation,
                "Retrieved span violated active spoiler fence boundary",
            ));
        }
        Ok(())
    }
}

/// Computes the exclusive visible character prefix `Φ(C)` in chapter `cursor.chapter_index`.
///
/// Validates coordinate consistency (`block_index`, `sentence_index`, and
/// `first_in_block <= s < end_in_block` when `chapter_char_count > 0`) across ALL
/// `FenceStrictness` modes (fail-closed `Err(AnchorState::InvalidCursor)` on any mismatch).
pub fn chapter_visible_prefix(
    coords: &DocumentCoordinates,
    chapter_char_count: u32,
    cursor: &ReadingCursor,
    strictness: FenceStrictness,
) -> Result<u32, AnchorState> {
    if !cursor.scroll_ratio.is_finite() {
        return Err(AnchorState::InvalidCursor);
    }

    if chapter_char_count == 0 {
        return if cursor.block_index == 0 && cursor.sentence_index == 0 {
            Ok(0)
        } else {
            Err(AnchorState::InvalidCursor)
        };
    }

    if coords.block_offsets.is_empty() || coords.sentence_offsets.is_empty() {
        return Err(AnchorState::InvalidCursor);
    }
    if !is_monotonic_within(&coords.block_offsets, chapter_char_count)
        || !is_monotonic_within(&coords.sentence_offsets, chapter_char_count)
    {
        return Err(AnchorState::InvalidCursor);
    }

    let b = cursor.block_index as usize;
    let s = cursor.sentence_index as usize;
    let &block_start = coords
        .block_offsets
        .get(b)
        .ok_or(AnchorState::InvalidCursor)?;
    if s >= coords.sentence_offsets.len() {
        return Err(AnchorState::InvalidCursor);
    }
    let block_end = coords
        .block_offsets
        .get(b + 1)
        .copied()
        .unwrap_or(chapter_char_count);
    if block_start >= block_end || block_end > chapter_char_count {
        return Err(AnchorState::InvalidCursor);
    }

    let first_in_block = coords
        .sentence_offsets
        .partition_point(|&off| off < block_start);
    let end_in_block = coords
        .sentence_offsets
        .partition_point(|&off| off < block_end);
    if !(first_in_block <= s && s < end_in_block) {
        return Err(AnchorState::InvalidCursor);
    }

    let limit = match strictness {
        FenceStrictness::Sentence => coords
            .sentence_offsets
            .get(s + 1)
            .copied()
            .map_or(block_end, |next| next.min(block_end)),
        FenceStrictness::Block => block_end,
        FenceStrictness::Chapter => chapter_char_count,
    };

    Ok(limit.min(chapter_char_count))
}

fn is_monotonic_within(offsets: &[u32], char_count: u32) -> bool {
    let mut prev: Option<u32> = None;
    for &off in offsets {
        if off >= char_count {
            return false;
        }
        if prev.is_some_and(|p| off < p) {
            return false;
        }
        prev = Some(off);
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn compute_fingerprint(
    document_id: &str,
    revision_id: &str,
    state: AnchorState,
    strictness: FenceStrictness,
    cursor_chapter: u32,
    cursor_block: u32,
    cursor_sentence: u32,
    cursor_char_limit: u32,
    ref_footnote_chapters: &[u32],
) -> String {
    let state_tag = match state {
        AnchorState::Ready => "ready",
        AnchorState::NoCursor => "no_cursor",
        AnchorState::InvalidCursor => "invalid_cursor",
    };
    let mut hasher = Sha256::new();
    hasher.update(b"lumi:fence:v1:");
    hasher.update(document_id.as_bytes());
    hasher.update(b"|");
    hasher.update(revision_id.as_bytes());
    hasher.update(b"|");
    hasher.update(state_tag.as_bytes());
    hasher.update(b"|");
    hasher.update(strictness.as_str().as_bytes());
    hasher.update(b"|");
    hasher.update(cursor_chapter.to_be_bytes());
    hasher.update(cursor_block.to_be_bytes());
    hasher.update(cursor_sentence.to_be_bytes());
    hasher.update(cursor_char_limit.to_be_bytes());
    for &fn_ch in ref_footnote_chapters {
        hasher.update(b",");
        hasher.update(fn_ch.to_be_bytes());
    }
    hex::encode(&hasher.finalize()[..16])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coordinates::build_coordinates;

    fn make_cursor(c: u32, b: u32, s: u32) -> ReadingCursor {
        ReadingCursor {
            chapter_index: c,
            block_index: b,
            sentence_index: s,
            scroll_ratio: 0.25,
            media_position_ms: None,
            revision_id: Some("rev_1".to_string()),
        }
    }

    #[test]
    fn computes_visible_prefix_and_validates_coords_across_all_strictness_modes() {
        let body = "First sentence. Second sentence.\n\nThird block sentence.";
        let len = body.chars().count() as u32;
        let coords = build_coordinates(0, body);

        let sent_lim = chapter_visible_prefix(
            &coords,
            len,
            &make_cursor(0, 0, 0),
            FenceStrictness::Sentence,
        )
        .unwrap();
        assert_eq!(sent_lim, coords.sentence_offsets[1]);

        let blk_lim =
            chapter_visible_prefix(&coords, len, &make_cursor(0, 0, 0), FenceStrictness::Block)
                .unwrap();
        assert_eq!(blk_lim, coords.block_offsets[1]);

        let ch_lim = chapter_visible_prefix(
            &coords,
            len,
            &make_cursor(0, 0, 0),
            FenceStrictness::Chapter,
        )
        .unwrap();
        assert_eq!(ch_lim, len);

        // Sentence 2 belongs to block 1, NOT block 0: MUST fail across all strictness modes!
        for mode in [
            FenceStrictness::Sentence,
            FenceStrictness::Block,
            FenceStrictness::Chapter,
        ] {
            assert_eq!(
                chapter_visible_prefix(&coords, len, &make_cursor(0, 0, 2), mode),
                Err(AnchorState::InvalidCursor)
            );
            assert_eq!(
                chapter_visible_prefix(&coords, len, &make_cursor(0, 9, 0), mode),
                Err(AnchorState::InvalidCursor)
            );
        }
    }

    #[test]
    fn empty_chapter_accepts_only_origin_cursor() {
        let coords = build_coordinates(0, "");
        assert_eq!(
            chapter_visible_prefix(&coords, 0, &make_cursor(0, 0, 0), FenceStrictness::Sentence),
            Ok(0)
        );
        assert_eq!(
            chapter_visible_prefix(&coords, 0, &make_cursor(0, 0, 1), FenceStrictness::Sentence),
            Err(AnchorState::InvalidCursor)
        );
    }

    #[test]
    fn zero_visible_blocks_everything() {
        let anchor = FenceAnchor::zero_visible(
            "doc_1".into(),
            "rev_1".into(),
            AnchorState::InvalidCursor,
            FenceStrictness::Sentence,
        );
        assert!(!anchor.is_enabled());
        assert!(!anchor.allows_position(0, false, 0, false));
        assert!(!anchor.allows_position(0, false, 1, true));
        assert!(!anchor.allows_position(1, true, 1, true));
    }
}
