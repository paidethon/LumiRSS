use std::env;
use std::fs;
use std::path::PathBuf;

use lumi_core::{
    error::{ApiErrorPayload, ErrorCode},
    models::{
        ActivateInviteRequest, Annotation, ApplyFilterRulesRequest, ApplyFilterRulesResponse,
        AuthSuccessResponse, BilingualDisplayMode, BlobObjectMeta, BlobObjectState,
        BlobUploadInitRequest, BlobUploadSession, BootstrapStatus, CommitBatchRequest,
        CommitBatchResponse, ConfigureE2eeRequest, ConfigureImapRequest, ConfigureSyncRequest,
        CreateInviteRequest, DictionaryEntry, DictionaryLookupResponse, DiscoveryCandidate,
        DiscoveryMethod, DocumentChapterSummary, DocumentChapterView, DocumentCoordinates,
        DocumentKind, DocumentState, DocumentStreamItem, DocumentStreamPage, DocumentStreamQuery,
        DocumentView, DomainCommand, DomainEvent, E2eeBackendKind, E2eeStatusSnapshot,
        E2eeSyncReport, EventActor, ExtractDocumentRequest, FilterCondition, FilterField,
        FilterMatchMode, FilterOperator, FilterRule, FilterRuleActions, FilterScope,
        FsrsMemoryState, ImapMailboxConfig, ImapPullResponse, ImportDictionaryRequest,
        ImportDictionaryResponse, ImportLibraryFileRequest, ImportLibraryFileResponse,
        InviteCreatedResponse, InviteSummary, LibraryDocumentMeta, LibraryFormat, LoginRequest,
        MediaAttachment, MediaKind, OpmlExportResponse, OpmlImportRequest, OpmlImportResponse,
        PreviewCaptureItem, PreviewCaptureRequest, PreviewCaptureResponse, ReadingCursor,
        RebuildReport, RefreshOutcomeKind, RefreshSourcesRequest, RefreshSourcesResponse,
        ReviewVocabCardRequest, ReviewVocabCardResponse, RotateE2eePassphraseRequest,
        RuleValidationState, RuntimeHabitat, SearchHit, SetupRequest, SiteCaptureRule,
        SiteCatalogEntry, SiteDiscoverRequest, SiteDiscoverResponse, Source,
        SourceCaptureRuleRecord, SourceFetchStatus, SourceKind, SourceRefreshOutcome,
        StoryClusterSummary, StoryDuplicateItem, StreamCursor, StreamFilterKind, StreamSortMode,
        SubscribeCaptureRequest, SubscribeSourceRequest, SubscribeSourceResponse, Subscription,
        SyncPullResponse, SyncPushRequest, SyncPushResponse, SyncRejectedEvent, SyncRunState,
        SyncStatusSnapshot, TocEntry, TranslateBlocksRequest, TranslateBlocksResponse,
        TranslatedBlockItem, TranslationProviderConfig, TranslationProviderKind, UnlockE2eeRequest,
        UpdateRegistrationPolicyRequest, UpsertTranslationProviderRequest, UserRole, UserSummary,
        ViewMode, VocabCard, VocabCardState, VocabReviewRating, VocabReviewRecord,
        VocabStatsSnapshot, WorkspaceSnapshot,
    },
};
use ts_rs::TS;

pub fn render_typescript_contracts() -> String {
    let declarations = [
        ErrorCode::decl(),
        ApiErrorPayload::decl(),
        RuntimeHabitat::decl(),
        UserRole::decl(),
        UserSummary::decl(),
        BootstrapStatus::decl(),
        SetupRequest::decl(),
        LoginRequest::decl(),
        AuthSuccessResponse::decl(),
        CreateInviteRequest::decl(),
        InviteSummary::decl(),
        InviteCreatedResponse::decl(),
        ActivateInviteRequest::decl(),
        UpdateRegistrationPolicyRequest::decl(),
        SourceKind::decl(),
        ViewMode::decl(),
        DocumentKind::decl(),
        MediaKind::decl(),
        MediaAttachment::decl(),
        SiteCaptureRule::decl(),
        SourceCaptureRuleRecord::decl(),
        SiteCatalogEntry::decl(),
        DiscoveryMethod::decl(),
        DiscoveryCandidate::decl(),
        SiteDiscoverRequest::decl(),
        SiteDiscoverResponse::decl(),
        PreviewCaptureRequest::decl(),
        PreviewCaptureItem::decl(),
        PreviewCaptureResponse::decl(),
        SubscribeCaptureRequest::decl(),
        FilterScope::decl(),
        FilterMatchMode::decl(),
        FilterField::decl(),
        FilterOperator::decl(),
        FilterCondition::decl(),
        FilterRuleActions::decl(),
        RuleValidationState::decl(),
        FilterRule::decl(),
        ApplyFilterRulesRequest::decl(),
        ApplyFilterRulesResponse::decl(),
        StreamSortMode::decl(),
        StreamFilterKind::decl(),
        StreamCursor::decl(),
        DocumentStreamQuery::decl(),
        StoryDuplicateItem::decl(),
        StoryClusterSummary::decl(),
        DocumentStreamItem::decl(),
        DocumentStreamPage::decl(),
        SourceFetchStatus::decl(),
        Source::decl(),
        Subscription::decl(),
        ReadingCursor::decl(),
        DocumentCoordinates::decl(),
        DocumentState::decl(),
        BlobObjectState::decl(),
        BlobUploadInitRequest::decl(),
        BlobUploadSession::decl(),
        BlobObjectMeta::decl(),
        LibraryFormat::decl(),
        TocEntry::decl(),
        LibraryDocumentMeta::decl(),
        DocumentChapterSummary::decl(),
        DocumentChapterView::decl(),
        ImportLibraryFileRequest::decl(),
        ImportLibraryFileResponse::decl(),
        ImapMailboxConfig::decl(),
        ConfigureImapRequest::decl(),
        ImapPullResponse::decl(),
        BilingualDisplayMode::decl(),
        TranslationProviderKind::decl(),
        TranslationProviderConfig::decl(),
        UpsertTranslationProviderRequest::decl(),
        TranslateBlocksRequest::decl(),
        TranslatedBlockItem::decl(),
        TranslateBlocksResponse::decl(),
        DictionaryEntry::decl(),
        DictionaryLookupResponse::decl(),
        ImportDictionaryRequest::decl(),
        ImportDictionaryResponse::decl(),
        VocabCardState::decl(),
        VocabReviewRating::decl(),
        FsrsMemoryState::decl(),
        VocabCard::decl(),
        VocabReviewRecord::decl(),
        ReviewVocabCardRequest::decl(),
        ReviewVocabCardResponse::decl(),
        VocabStatsSnapshot::decl(),
        E2eeBackendKind::decl(),
        E2eeStatusSnapshot::decl(),
        ConfigureE2eeRequest::decl(),
        UnlockE2eeRequest::decl(),
        RotateE2eePassphraseRequest::decl(),
        E2eeSyncReport::decl(),
        DocumentView::decl(),
        Annotation::decl(),
        EventActor::decl(),
        DomainCommand::decl(),
        DomainEvent::decl(),
        CommitBatchRequest::decl(),
        CommitBatchResponse::decl(),
        SyncRejectedEvent::decl(),
        SyncPullResponse::decl(),
        SyncPushRequest::decl(),
        SyncPushResponse::decl(),
        SearchHit::decl(),
        WorkspaceSnapshot::decl(),
        RebuildReport::decl(),
        SubscribeSourceRequest::decl(),
        RefreshOutcomeKind::decl(),
        SourceRefreshOutcome::decl(),
        SubscribeSourceResponse::decl(),
        RefreshSourcesRequest::decl(),
        RefreshSourcesResponse::decl(),
        ExtractDocumentRequest::decl(),
        OpmlImportRequest::decl(),
        OpmlImportResponse::decl(),
        OpmlExportResponse::decl(),
        SyncRunState::decl(),
        ConfigureSyncRequest::decl(),
        SyncStatusSnapshot::decl(),
    ];

    let mut out = String::from(
        "// AUTO-GENERATED — DO NOT EDIT\n// Generated by `cargo run -p lumi-typegen` from `crates/lumi-core`.\n\n",
    );
    for decl in declarations {
        out.push_str("export ");
        out.push_str(decl.trim());
        out.push_str("\n\n");
    }
    out
}

fn main() -> anyhow::Result<()> {
    let check_only = env::args().any(|a| a == "--check");
    let workspace_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| anyhow::anyhow!("Cannot locate workspace root"))?
        .to_path_buf();

    let target_file = workspace_root
        .join("packages")
        .join("contracts")
        .join("src")
        .join("generated.ts");

    let expected = render_typescript_contracts();

    if check_only {
        let actual = fs::read_to_string(&target_file).unwrap_or_default();
        if actual != expected {
            anyhow::bail!(
                "TypeScript contract drift detected in {}. Run `pnpm typegen` to update.",
                target_file.display()
            );
        }
        println!("TypeScript contracts are up-to-date.");
        return Ok(());
    }

    if let Some(parent) = target_file.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&target_file, expected)?;
    println!("Wrote TypeScript contracts to {}", target_file.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_non_empty_auto_generated_banner() {
        let rendered = render_typescript_contracts();
        assert!(rendered.starts_with("// AUTO-GENERATED — DO NOT EDIT"));
        assert!(rendered.contains("export type DomainCommand"));
        assert!(rendered.contains("export type WorkspaceSnapshot"));
        assert!(rendered.contains("export type DocumentStreamPage"));
        assert!(rendered.contains("export type SiteCaptureRule"));
        assert!(rendered.contains("export type FilterRule"));
        assert!(rendered.contains("export type LibraryDocumentMeta"));
        assert!(rendered.contains("export type TranslateBlocksResponse"));
        assert!(rendered.contains("export type VocabCard"));
        assert!(rendered.contains("export type E2eeStatusSnapshot"));
    }
}
