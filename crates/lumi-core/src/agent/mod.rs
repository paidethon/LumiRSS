//! Milestone M4 Pillar 1: Hard Spoiler-Fence Reading Agent Kernel.
//!
//! All storage access inside `agent`, `synthesis`, and `plugin` passes exclusively through
//! [`FencedStoreView`] in [`raw_access`] (statically enforced by `scripts/check_agent_fence.mjs`).

pub mod citation;
pub mod fence;
pub mod guard;
pub mod provider;
pub mod raw_access;
pub mod scoped_view;

use serde::Serialize;

use crate::models::{FenceManifest, FencedSpan};

pub use citation::{
    deterministic_knowledge_edge_id, deterministic_knowledge_entity_id, escape_untrusted_xml_attr,
    escape_untrusted_xml_text, normalize_entity_name, parse_lumi_citation_uri,
};
pub use fence::{chapter_visible_prefix, FenceAnchor};
pub use guard::OutputFenceGuard;
pub use provider::AiProviderService;
pub use raw_access::FencedStoreView;
pub use scoped_view::ScopedFencedView;

/// Immutable fenced context bundle. Fields are private; intentionally does NOT derive
/// `Deserialize` or `Default` so un-fenced context can never be constructed outside `raw_access`.
#[derive(Debug, Clone)]
pub struct FencedContextBundle {
    prompt_text: String,
    spans: Vec<FencedSpan>,
    manifest: FenceManifest,
    anchor: FenceAnchor,
    document_title: String,
}

impl FencedContextBundle {
    pub(crate) fn new(
        prompt_text: String,
        spans: Vec<FencedSpan>,
        manifest: FenceManifest,
        anchor: FenceAnchor,
        document_title: String,
    ) -> Self {
        Self {
            prompt_text,
            spans,
            manifest,
            anchor,
            document_title,
        }
    }

    pub fn prompt_text(&self) -> &str {
        &self.prompt_text
    }

    pub fn spans(&self) -> &[FencedSpan] {
        &self.spans
    }

    pub fn manifest(&self) -> &FenceManifest {
        &self.manifest
    }

    pub fn anchor(&self) -> &FenceAnchor {
        &self.anchor
    }

    pub fn document_title(&self) -> &str {
        &self.document_title
    }
}

/// Safe spoiler-fenced view of a reader highlight / note item.
#[derive(Debug, Clone, Serialize)]
pub struct FencedHighlightItem {
    pub id: String,
    pub document_id: String,
    pub revision_id: String,
    pub chapter_index: u32,
    pub block_index: u32,
    pub sentence_index: u32,
    pub char_start: u32,
    pub char_end: u32,
    pub excerpt: String,
    pub user_comment: String,
    pub color: String,
    pub updated_at: i64,
}

/// Safe spoiler-fenced view of a due vocabulary card (out-of-fence book cards are omitted).
#[derive(Debug, Clone, Serialize)]
pub struct FencedVocabItem {
    pub id: String,
    pub word: String,
    pub normalized_lemma: String,
    pub definition: String,
    pub translation: Option<String>,
    pub document_id: Option<String>,
    pub chapter_index: u32,
    pub block_index: u32,
    pub sentence_index: u32,
    pub usage_excerpt: String,
    pub source_title: Option<String>,
    pub due_at: i64,
}

/// Safe metadata view of an unread stream candidate for Daily Digest ranking.
#[derive(Debug, Clone, Serialize)]
pub struct FencedStreamCandidate {
    pub document_id: String,
    pub source_id: Option<String>,
    pub source_title: Option<String>,
    pub folder: Option<String>,
    pub title: String,
    pub excerpt_summary: String,
    pub published_at: i64,
    pub is_starred: bool,
    pub simhash: Option<u64>,
}
