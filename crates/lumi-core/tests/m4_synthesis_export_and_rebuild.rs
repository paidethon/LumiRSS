#![forbid(unsafe_code)]

//! Milestone M4 integration tests for Knowledge Synthesis, multi-peer convergence,
//! atomic entity merging with tombstone protection, forward-compatible `EventActor::Unknown`
//! sync events, `EventActor::Agent` curation safety, `rebuild_projections()` byte equality,
//! citation-linked Daily Digests with cloud egress gating, and managed-block Obsidian/Markdown
//! export (directory + ZIP).

use std::collections::BTreeMap;
use std::fs;
use std::io::{Cursor, Read as _};

use lumi_core::agent::{
    deterministic_knowledge_edge_id, deterministic_knowledge_entity_id, normalize_entity_name,
    AiProviderService, FencedStoreView,
};
use lumi_core::coordinates::{chapter_content_sha256, normalize_plain_text};
use lumi_core::models::{
    AgentProposalKind, AgentProposalState, AiProviderKind, AnchorState, CitationAnchor,
    ContextPurpose, DocumentKind, DomainCommand, DomainEvent, EgressScopeKind, EventActor,
    ExportConflictKind, ExportTargetKind, ExtractKnowledgeRequest, GenerateDailyDigestRequest,
    KnowledgeEntityKind, KnowledgeRelation, LibraryFormat, MergeKnowledgeEntityRequest,
    PluginAuditDecision, ReadingCursor, SynthesisExportRequest, SynthesisNoteKind,
    UpsertAiEgressGrantRequest, UpsertAiProviderRequest,
};
use lumi_core::net::SsrfGuard;
use lumi_core::secrets::SecretVault;
use lumi_core::synthesis::{
    confirm_agent_proposal, export_to_directory, extract_knowledge, generate_daily_digest,
    get_knowledge_graph, merge_knowledge_entity, render_export_bundle, render_export_zip,
};
use lumi_core::UserStore;
use tempfile::{tempdir, TempDir};
use zip::ZipArchive;

const BASE_TS: i64 = 1_760_100_000_000;
const UNREAD_SYNTH_CANARY: &str = "LUMI-CANARY-SYNTH-8831";
const UNREAD_NOCURSOR_CANARY: &str = "DIGEST-SECRET-NOCURSOR-7712";
const UNREAD_ACTIVE_CH1_CANARY: &str = "DIGEST-SECRET-CH1-8832";

struct TestEnv {
    _dir: TempDir,
    store: UserStore,
    vault: SecretVault,
    ai: AiProviderService,
}

fn setup_env() -> TestEnv {
    let dir = tempdir().expect("create temp dir");
    let store = UserStore::open_empty(dir.path().join("lumi.sqlite")).expect("open user store");
    let vault = SecretVault::new(dir.path().join("secrets.json"));
    let ai = AiProviderService::new(SsrfGuard::default());
    TestEnv {
        _dir: dir,
        store,
        vault,
        ai,
    }
}

fn entity_cmd(
    kind: KnowledgeEntityKind,
    canonical_name: &str,
    aliases: Vec<&str>,
    description: &str,
) -> (String, DomainCommand) {
    let norm = normalize_entity_name(canonical_name);
    let id = deterministic_knowledge_entity_id(kind, &norm);
    let cmd = DomainCommand::UpsertKnowledgeEntity {
        id: id.clone(),
        entity_kind: kind,
        canonical_name: canonical_name.to_owned(),
        name_norm: norm,
        aliases: aliases.into_iter().map(str::to_owned).collect(),
        description: description.to_owned(),
    };
    (id, cmd)
}

fn make_anchor(doc_id: &str, rev: &str, c: u32, b: u32, s: u32, quote: &str) -> CitationAnchor {
    CitationAnchor {
        document_id: doc_id.to_owned(),
        revision_id: rev.to_owned(),
        chapter_index: c,
        block_index: b,
        sentence_index: s,
        char_start: 0,
        char_end: quote.chars().count() as u32,
        quote_sha256: chapter_content_sha256(quote),
        quote_prefix: quote.chars().take(48).collect(),
    }
}

fn ingest_stream_cmd(id: &str, title: &str, plain: &str, published_at: i64) -> DomainCommand {
    let norm = normalize_plain_text(plain);
    DomainCommand::IngestDocument {
        id: id.to_owned(),
        source_id: None,
        kind: DocumentKind::StreamItem,
        canonical_url: Some(format!("https://example.com/{id}")),
        title: title.to_owned(),
        author: Some("Editorial Desk".to_owned()),
        summary: norm.chars().take(140).collect(),
        content_html: format!("<p>{norm}</p>"),
        plain_text: norm,
        published_at,
        published_at_estimated: None,
        attachments: None,
        thread_parent_id: None,
    }
}

fn two_chapter_book_cmds(
    doc_id: &str,
    rev: &str,
    title: &str,
    ch0_text: &str,
    ch1_text: &str,
    published_at: i64,
) -> Vec<DomainCommand> {
    let ch0 = normalize_plain_text(ch0_text);
    let ch1 = normalize_plain_text(ch1_text);
    vec![
        DomainCommand::ImportLibraryDocument {
            document_id: doc_id.to_owned(),
            source_id: None,
            format: LibraryFormat::Epub,
            title: title.to_owned(),
            author: Some("Archival Author".to_owned()),
            summary: "Two-chapter synthesis fixture.".to_owned(),
            published_at,
            blob_sha256: None,
            blob_mime: None,
            blob_bytes: None,
            total_chapters: 2,
            linear_chapters: 2,
            toc: Vec::new(),
            language: Some("en".to_owned()),
            isbn: None,
            publisher: None,
            revision_id: rev.to_owned(),
        },
        DomainCommand::AttachLibraryChapter {
            document_id: doc_id.to_owned(),
            revision_id: rev.to_owned(),
            chapter_index: 0,
            part_index: 0,
            total_parts: 1,
            title: "Chapter 0".to_owned(),
            content_html_part: format!("<p>{ch0}</p>"),
            plain_text_part: ch0.clone(),
            is_nonlinear: false,
            source_href: Some("ch0.xhtml".to_owned()),
            chapter_key: Some("ch0.xhtml".to_owned()),
            expected_chapter_sha256: Some(chapter_content_sha256(&ch0)),
            expected_char_count: Some(ch0.chars().count() as u32),
        },
        DomainCommand::AttachLibraryChapter {
            document_id: doc_id.to_owned(),
            revision_id: rev.to_owned(),
            chapter_index: 1,
            part_index: 0,
            total_parts: 1,
            title: "Chapter 1".to_owned(),
            content_html_part: format!("<p>{ch1}</p>"),
            plain_text_part: ch1.clone(),
            is_nonlinear: false,
            source_href: Some("ch1.xhtml".to_owned()),
            chapter_key: Some("ch1.xhtml".to_owned()),
            expected_chapter_sha256: Some(chapter_content_sha256(&ch1)),
            expected_char_count: Some(ch1.chars().count() as u32),
        },
    ]
}

fn projection_snapshot_json(view: &FencedStoreView<'_>) -> (String, String, String) {
    let mut entities = view.list_knowledge_entities().expect("list entities");
    entities.sort_by(|a, b| a.id.cmp(&b.id));
    let mut edges = view.list_knowledge_edges().expect("list edges");
    edges.sort_by(|a, b| a.id.cmp(&b.id));
    let mut notes = view.list_synthesis_notes().expect("list notes");
    notes.sort_by(|a, b| a.id.cmp(&b.id));
    (
        serde_json::to_string(&entities).expect("serialize entities"),
        serde_json::to_string(&edges).expect("serialize edges"),
        serde_json::to_string(&notes).expect("serialize notes"),
    )
}

#[test]
fn cross_stream_and_book_extraction_respects_fence_and_confirms_as_user() {
    let env = setup_env();
    let mut cmds = vec![ingest_stream_cmd(
        "stream-computing-1",
        "Notes on Mechanical Engines",
        "Ada Lovelace collaborated with Charles Babbage while annotating 《Analytical Notes》. Ada Lovelace and Charles Babbage designed tables for 《Analytical Notes》.",
        BASE_TS,
    )];
    cmds.extend(two_chapter_book_cmds(
        "book-computing-1",
        "rev-comp-1",
        "Victorian Computing",
        "Ada Lovelace corresponded frequently with Charles Babbage about 《Analytical Notes》 in London. Later Ada Lovelace refined the loop inside 《Analytical Notes》.",
        &format!(
            "Baron Spoiler plotted with Baron Spoiler using {UNREAD_SYNTH_CANARY} and 《Forbidden Sequel》 inside unread chapter one."
        ),
        BASE_TS + 1_000,
    ));
    env.store
        .commit_events(EventActor::User, &cmds)
        .expect("seed stream and book");

    // Advance book cursor to Ch.0 Sentence 1; Ch.1 remains completely behind the fence.
    env.store
        .commit_events(
            EventActor::User,
            &[DomainCommand::SetDocumentState {
                document_id: "book-computing-1".to_owned(),
                is_read: None,
                is_starred: None,
                read_later: None,
                progress_observed_at: Some(BASE_TS + 2_000),
                cursor: Some(ReadingCursor {
                    chapter_index: 0,
                    block_index: 0,
                    sentence_index: 1,
                    scroll_ratio: 0.5,
                    media_position_ms: None,
                    revision_id: Some("rev-comp-1".to_owned()),
                }),
                rule_id: None,
            }],
        )
        .expect("set book cursor");

    let view = FencedStoreView::new(&env.store);
    let extracted = extract_knowledge(
        &view,
        &ExtractKnowledgeRequest {
            document_ids: None,
            auto_confirm: false,
        },
    )
    .expect("extract knowledge proposals");
    assert_eq!(extracted.evaluated_documents, 2);
    assert!(extracted.fenced_spans_scanned >= 4);
    assert!(extracted.proposals_created > 0);
    assert_eq!(extracted.committed_entities, 0);
    assert_eq!(extracted.committed_edges, 0);

    let pending = view
        .list_agent_proposals(Some(AgentProposalState::NeedsConfirmation))
        .expect("list pending proposals");
    assert!(!pending.is_empty());
    assert!(
        pending
            .iter()
            .any(|p| p.proposal_kind == AgentProposalKind::Entity),
        "expected at least one entity proposal"
    );

    // Unread Ch.1 entities and canary must never leak into proposals.
    for proposal in &pending {
        assert!(!proposal.payload_json.contains(UNREAD_SYNTH_CANARY));
        assert!(!proposal.payload_json.contains("Baron Spoiler"));
        assert!(!proposal.payload_json.contains("Forbidden Sequel"));
    }

    // Confirm every proposal and assert every committed DomainEvent uses `EventActor::User`.
    for proposal in &pending {
        let resp = confirm_agent_proposal(&view, &proposal.id).expect("confirm proposal");
        assert_eq!(resp.applied_events.len(), 1);
        assert_eq!(
            resp.applied_events[0].actor,
            EventActor::User,
            "confirm_agent_proposal must commit as EventActor::User"
        );
        // Re-confirming an already confirmed proposal is idempotent (no new events).
        let replay = confirm_agent_proposal(&view, &proposal.id).expect("re-confirm proposal");
        assert!(replay.applied_events.is_empty());
    }

    let entities = view
        .list_knowledge_entities()
        .expect("entities after confirm");
    assert!(!entities.is_empty());
    assert!(
        entities
            .iter()
            .any(|e| e.canonical_name.contains("Lovelace")
                || e.canonical_name.contains("Babbage")
                || e.canonical_name.contains("Analytical Notes")),
        "expected cross-document entities to be extracted and confirmed: {entities:?}"
    );
    let confirmed_edges = view.list_knowledge_edges().expect("edges after confirm");
    assert!(
        confirmed_edges
            .iter()
            .any(|edge| edge.relation == KnowledgeRelation::CoOccursWith),
        "expected symmetric CoOccursWith edge across co-occurring entities"
    );
}

#[test]
fn symmetric_edge_canonicalization_and_dual_order_multipeer_replay_converge() {
    let (id_alpha, cmd_alpha) = entity_cmd(
        KnowledgeEntityKind::Person,
        "Ada Lovelace",
        vec!["Countess of Lovelace"],
        "Mathematician",
    );
    let (id_beta, cmd_beta) = entity_cmd(
        KnowledgeEntityKind::Person,
        "Charles Babbage",
        vec!["Babbage"],
        "Inventor",
    );
    let (low_id, high_id) = if id_alpha < id_beta {
        (id_alpha.clone(), id_beta.clone())
    } else {
        (id_beta.clone(), id_alpha.clone())
    };

    // Symmetric CoOccursWith IDs must be identical for (A, B) and (B, A).
    let edge_id_ab =
        deterministic_knowledge_edge_id(KnowledgeRelation::CoOccursWith, &low_id, &high_id);
    let edge_id_ba =
        deterministic_knowledge_edge_id(KnowledgeRelation::CoOccursWith, &high_id, &low_id);
    assert_eq!(edge_id_ab, edge_id_ba);

    let ev_entity_a = DomainEvent {
        seq: 0,
        event_id: "ev_ent_a".to_owned(),
        hlc_ts: BASE_TS + 10,
        actor: EventActor::User,
        command: cmd_alpha,
    };
    let ev_entity_b = DomainEvent {
        seq: 0,
        event_id: "ev_ent_b".to_owned(),
        hlc_ts: BASE_TS + 20,
        actor: EventActor::User,
        command: cmd_beta,
    };
    let ev_edge_ab = DomainEvent {
        seq: 0,
        event_id: "ev_edge_ab".to_owned(),
        hlc_ts: BASE_TS + 30,
        actor: EventActor::User,
        command: DomainCommand::UpsertKnowledgeEdge {
            id: edge_id_ab,
            relation: KnowledgeRelation::CoOccursWith,
            from_entity_id: low_id.clone(),
            to_entity_id: high_id.clone(),
            strength_milli: 600,
            evidence: vec![make_anchor("doc-a", "rev-1", 0, 0, 0, "Ada met Charles.")],
        },
    };
    // Reversed endpoints (high_id -> low_id) with higher HLC must merge onto the exact same canonical edge!
    let ev_edge_ba = DomainEvent {
        seq: 0,
        event_id: "ev_edge_ba".to_owned(),
        hlc_ts: BASE_TS + 40,
        actor: EventActor::User,
        command: DomainCommand::UpsertKnowledgeEdge {
            id: edge_id_ba,
            relation: KnowledgeRelation::CoOccursWith,
            from_entity_id: high_id.clone(),
            to_entity_id: low_id.clone(),
            strength_milli: 920,
            evidence: vec![make_anchor("doc-b", "rev-1", 0, 0, 1, "Charles wrote Ada.")],
        },
    };

    // Dual-order [entity, edge] multi-peer replay: forward vs edge-before-entity reversed.
    let peer_fwd = setup_env();
    let peer_rev = setup_env();
    let r_fwd = peer_fwd
        .store
        .apply_remote_events(&[
            ev_entity_a.clone(),
            ev_entity_b.clone(),
            ev_edge_ab.clone(),
            ev_edge_ba.clone(),
        ])
        .expect("apply forward");
    let r_rev = peer_rev
        .store
        .apply_remote_events(&[ev_edge_ba, ev_edge_ab, ev_entity_b, ev_entity_a])
        .expect("apply reversed (edge before entity)");
    assert_eq!(r_fwd.accepted, 4);
    assert_eq!(r_rev.accepted, 4);

    let view_fwd = FencedStoreView::new(&peer_fwd.store);
    let view_rev = FencedStoreView::new(&peer_rev.store);
    let edges_fwd = view_fwd.list_knowledge_edges().expect("fwd edges");
    assert_eq!(
        edges_fwd.len(),
        1,
        "symmetric (B, A) and (A, B) must collapse into one edge"
    );
    assert_eq!(edges_fwd[0].from_entity_id, low_id);
    assert_eq!(edges_fwd[0].to_entity_id, high_id);
    assert_eq!(edges_fwd[0].strength_milli, 920);
    assert_eq!(
        projection_snapshot_json(&view_fwd),
        projection_snapshot_json(&view_rev),
        "dual-order [entity, edge] replay must converge byte-for-byte"
    );

    // Dual-order [re-import, cursor] replay convergence.
    let doc_id = "book-dual-reimport";
    let v1_cmds = two_chapter_book_cmds(
        doc_id,
        "rev-v1",
        "Dual Order Book",
        "First v1.",
        "Second v1.",
        BASE_TS,
    );
    let v2_cmds = two_chapter_book_cmds(
        doc_id,
        "rev-v2",
        "Dual Order Book",
        "First v2.",
        "Second v2.",
        BASE_TS + 200,
    );
    let scaffold: Vec<DomainEvent> = v1_cmds
        .into_iter()
        .enumerate()
        .map(|(i, command)| DomainEvent {
            seq: 0,
            event_id: format!("dual_v1_{i}"),
            hlc_ts: BASE_TS + 100,
            actor: EventActor::User,
            command,
        })
        .collect();
    let reimport_v2: Vec<DomainEvent> = v2_cmds
        .into_iter()
        .enumerate()
        .map(|(i, command)| DomainEvent {
            seq: 0,
            event_id: format!("dual_v2_{i}"),
            hlc_ts: BASE_TS + 300,
            actor: EventActor::User,
            command,
        })
        .collect();
    let old_cursor_ev = DomainEvent {
        seq: 0,
        event_id: "dual_cursor_old".to_owned(),
        hlc_ts: BASE_TS + 200,
        actor: EventActor::User,
        command: DomainCommand::SetDocumentState {
            document_id: doc_id.to_owned(),
            is_read: None,
            is_starred: None,
            read_later: None,
            progress_observed_at: Some(BASE_TS + 200),
            cursor: Some(ReadingCursor {
                chapter_index: 0,
                block_index: 0,
                sentence_index: 0,
                scroll_ratio: 0.1,
                media_position_ms: None,
                revision_id: Some("rev-v1".to_owned()),
            }),
            rule_id: None,
        },
    };

    let book_peer_a = setup_env();
    let book_peer_b = setup_env();
    book_peer_a
        .store
        .apply_remote_events(&scaffold)
        .expect("scaffold a");
    book_peer_b
        .store
        .apply_remote_events(&scaffold)
        .expect("scaffold b");

    // Order A: [re-import, cursor]
    let mut order_a = reimport_v2.clone();
    order_a.push(old_cursor_ev.clone());
    book_peer_a
        .store
        .apply_remote_events(&order_a)
        .expect("order a");

    // Order B: [cursor, re-import]
    let mut order_b = vec![old_cursor_ev];
    order_b.extend(reimport_v2);
    book_peer_b
        .store
        .apply_remote_events(&order_b)
        .expect("order b");

    let meta_a = book_peer_a
        .store
        .get_library_document_meta(doc_id)
        .expect("meta a");
    let meta_b = book_peer_b
        .store
        .get_library_document_meta(doc_id)
        .expect("meta b");
    assert_eq!(meta_a, meta_b);
    let anchor_a = FencedStoreView::new(&book_peer_a.store)
        .resolve_anchor(doc_id, None)
        .expect("anchor a");
    let anchor_b = FencedStoreView::new(&book_peer_b.store)
        .resolve_anchor(doc_id, None)
        .expect("anchor b");
    assert_eq!(anchor_a.state(), AnchorState::InvalidCursor);
    assert_eq!(anchor_a, anchor_b);
}

#[test]
fn atomic_merge_knowledge_entity_repoints_edges_and_notes_with_tombstone_protection() {
    let env = setup_env();
    let (old_id, cmd_old) = entity_cmd(
        KnowledgeEntityKind::Person,
        "Babbage",
        vec!["Mr. Babbage"],
        "Lucasian Professor of Mathematics.",
    );
    let (peer_id, cmd_peer) = entity_cmd(
        KnowledgeEntityKind::Person,
        "Ada Lovelace",
        vec![],
        "First computer programmer.",
    );
    let (cf, ct) = if old_id < peer_id {
        (old_id.clone(), peer_id.clone())
    } else {
        (peer_id.clone(), old_id.clone())
    };
    let old_edge_id = deterministic_knowledge_edge_id(KnowledgeRelation::CoOccursWith, &cf, &ct);
    let anchor = make_anchor("stream-1", "stream:abc", 0, 0, 0, "Babbage met Lovelace.");

    let init = env
        .store
        .commit_events(
            EventActor::User,
            &[
                cmd_old.clone(),
                cmd_peer,
                DomainCommand::UpsertKnowledgeEdge {
                    id: old_edge_id,
                    relation: KnowledgeRelation::CoOccursWith,
                    from_entity_id: cf,
                    to_entity_id: ct,
                    strength_milli: 850,
                    evidence: vec![anchor.clone()],
                },
                DomainCommand::SaveSynthesisNote {
                    id: "note-merge-1".to_owned(),
                    title: "Engine Collaboration".to_owned(),
                    note_kind: SynthesisNoteKind::Synthesis,
                    markdown: "Notes covering Babbage and Lovelace.".to_owned(),
                    entity_ids: vec![old_id.clone(), peer_id.clone()],
                    anchors: vec![anchor.clone()],
                    provenance: None,
                },
            ],
        )
        .expect("seed merge graph");
    let pre_merge_hlc = init.applied_events.last().expect("event").hlc_ts;

    let view = FencedStoreView::new(&env.store);
    let merged_resp = merge_knowledge_entity(
        &view,
        &MergeKnowledgeEntityRequest {
            old_entity_id: old_id.clone(),
            new_canonical_name: "Charles Babbage".to_owned(),
            extra_aliases: Some(vec!["C. Babbage".to_owned()]),
        },
    )
    .expect("merge_knowledge_entity");
    assert!(
        merged_resp
            .applied_events
            .iter()
            .all(|ev| ev.actor == EventActor::User),
        "merge batch must commit atomically as EventActor::User"
    );

    let new_norm = normalize_entity_name("Charles Babbage");
    let new_id = deterministic_knowledge_entity_id(KnowledgeEntityKind::Person, &new_norm);
    assert_ne!(old_id, new_id);

    let entities = view.list_knowledge_entities().expect("entities post-merge");
    assert!(
        entities.iter().all(|e| e.id != old_id),
        "old_id must be deleted"
    );
    let merged = entities
        .iter()
        .find(|e| e.id == new_id)
        .expect("new_id must exist");
    assert_eq!(merged.canonical_name, "Charles Babbage");
    assert!(merged.aliases.iter().any(|a| a == "C. Babbage"));
    assert!(merged.aliases.iter().any(|a| a == "Babbage"));

    let edges = view.list_knowledge_edges().expect("edges post-merge");
    assert_eq!(edges.len(), 1);
    assert!(edges[0].from_entity_id != old_id && edges[0].to_entity_id != old_id);
    assert!(
        (edges[0].from_entity_id == new_id && edges[0].to_entity_id == peer_id)
            || (edges[0].from_entity_id == peer_id && edges[0].to_entity_id == new_id),
        "incident edge must re-point to new_id"
    );

    let notes = view.list_synthesis_notes().expect("notes post-merge");
    assert_eq!(notes.len(), 1);
    assert!(notes[0].entity_ids.contains(&new_id));
    assert!(!notes[0].entity_ids.contains(&old_id));

    // Tombstone protection (Note F): a stale concurrent remote upsert with older HLC must NOT resurrect old_id.
    let stale_resurrection = DomainEvent {
        seq: 0,
        event_id: "ev_stale_resurrect_old".to_owned(),
        hlc_ts: pre_merge_hlc.saturating_sub(1),
        actor: EventActor::User,
        command: cmd_old,
    };
    let stale_edge_to_old = DomainEvent {
        seq: 0,
        event_id: "ev_concurrent_dangling_edge".to_owned(),
        hlc_ts: pre_merge_hlc + 10_000,
        actor: EventActor::User,
        command: DomainCommand::UpsertKnowledgeEdge {
            id: deterministic_knowledge_edge_id(KnowledgeRelation::Cites, &peer_id, &old_id),
            relation: KnowledgeRelation::Cites,
            from_entity_id: peer_id.clone(),
            to_entity_id: old_id.clone(),
            strength_milli: 500,
            evidence: vec![anchor],
        },
    };
    env.store
        .apply_remote_events(&[stale_resurrection, stale_edge_to_old])
        .expect("apply stale remote events");

    assert!(
        view.list_knowledge_entities()
            .expect("entities after stale")
            .iter()
            .all(|e| e.id != old_id),
        "tombstone must block stale resurrection of merged old_id"
    );
    let graph = get_knowledge_graph(&view).expect("knowledge graph");
    assert!(
        graph
            .edges
            .iter()
            .all(|e| e.from_entity_id != old_id && e.to_entity_id != old_id),
        "read-time graph query must filter out dangling concurrent edges referencing deleted old_id"
    );

    // Tombstone suppression must remain identical after `rebuild_projections()`.
    let before_rebuild = projection_snapshot_json(&view);
    env.store
        .rebuild_projections()
        .expect("rebuild after merge");
    assert_eq!(before_rebuild, projection_snapshot_json(&view));
}

#[test]
fn unknown_remote_actor_is_inert_live_and_after_rebuild() {
    let env = setup_env();
    let (ent_id, ent_cmd) = entity_cmd(
        KnowledgeEntityKind::Concept,
        "Future Actor Concept",
        vec![],
        "Should remain inert until core supports this actor.",
    );
    let raw_cmd_json = serde_json::to_string(&ent_cmd).expect("serialize command");
    let raw_event_json = serde_json::json!({
        "seq": 99,
        "event_id": "ev_future_mcp_actor_1",
        "hlc_ts": BASE_TS + 500,
        "actor": "future_mcp_actor",
        "command": ent_cmd,
    })
    .to_string();

    let incoming: DomainEvent =
        serde_json::from_str(&raw_event_json).expect("deserialize unknown actor event");
    assert_eq!(
        incoming.actor,
        EventActor::Unknown("future_mcp_actor".to_owned())
    );

    let mut raw_map = BTreeMap::new();
    raw_map.insert("ev_future_mcp_actor_1".to_owned(), raw_cmd_json);

    let push = env
        .store
        .apply_remote_events_with_raw(&[incoming], Some(&raw_map))
        .expect("apply remote unknown actor event");
    assert_eq!(push.accepted, 1);
    assert!(push.rejected.is_empty());

    // Confirm raw event row is preserved in `domain_events` without escalating to `user`.
    let stored_actor: String = env
        .store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT actor FROM domain_events WHERE event_id = 'ev_future_mcp_actor_1'",
                [],
                |row| row.get(0),
            )
            .map_err(Into::into)
        })
        .expect("query stored actor");
    assert_ne!(
        stored_actor, "user",
        "unknown actor must never escalate to user"
    );

    let view = FencedStoreView::new(&env.store);
    assert!(
        view.list_knowledge_entities()
            .expect("live entities")
            .iter()
            .all(|e| e.id != ent_id),
        "unknown actor remote event must be a live no-op"
    );

    env.store
        .rebuild_projections()
        .expect("rebuild projections");
    assert!(
        view.list_knowledge_entities()
            .expect("rebuilt entities")
            .iter()
            .all(|e| e.id != ent_id),
        "unknown actor remote event must remain an identical no-op after rebuild_projections()"
    );
}

#[test]
fn agent_entity_upsert_fills_empty_description_without_overwriting_user_curation() {
    let env = setup_env();
    let (id, user_empty) = entity_cmd(
        KnowledgeEntityKind::Concept,
        "Event Sourcing",
        vec!["event-log"],
        "",
    );
    env.store
        .commit_events(EventActor::User, &[user_empty])
        .expect("user creates empty-description entity");

    // Agent fills empty description and merges alias.
    let (_, agent_fill) = entity_cmd(
        KnowledgeEntityKind::Concept,
        "Event Sourcing",
        vec!["append-only log"],
        "Agent initial summary of event sourcing.",
    );
    env.store
        .commit_events(EventActor::Agent, &[agent_fill])
        .expect("agent fills empty description");

    let view = FencedStoreView::new(&env.store);
    let after_fill = view
        .list_knowledge_entities()
        .expect("list after fill")
        .into_iter()
        .find(|e| e.id == id)
        .expect("entity exists");
    assert_eq!(
        after_fill.description,
        "Agent initial summary of event sourcing."
    );
    assert!(after_fill.aliases.iter().any(|a| a == "event-log"));
    assert!(after_fill.aliases.iter().any(|a| a == "append-only log"));

    // User sets curated non-empty description.
    let (_, user_curated) = entity_cmd(
        KnowledgeEntityKind::Concept,
        "Event Sourcing",
        vec!["event-log"],
        "User-curated canonical architecture note.",
    );
    env.store
        .commit_events(EventActor::User, &[user_curated])
        .expect("user curates description");

    // Agent tries to overwrite non-empty description while adding a new alias.
    let (_, agent_overwrite) = entity_cmd(
        KnowledgeEntityKind::Concept,
        "Event Sourcing",
        vec!["deterministic replay"],
        "CLOBBERED BY AGENT — MUST NOT WIN",
    );
    env.store
        .commit_events(EventActor::Agent, &[agent_overwrite])
        .expect("agent second upsert");

    let check_curated = || {
        let ent = view
            .list_knowledge_entities()
            .expect("list entities")
            .into_iter()
            .find(|e| e.id == id)
            .expect("entity exists");
        assert_eq!(
            ent.description, "User-curated canonical architecture note.",
            "Agent must never overwrite non-empty user-curated description"
        );
        assert!(ent.aliases.iter().any(|a| a == "deterministic replay"));
        assert!(ent.aliases.iter().any(|a| a == "event-log"));
    };

    check_curated();
    env.store
        .rebuild_projections()
        .expect("rebuild projections");
    check_curated();
}

#[tokio::test]
async fn rebuild_projections_is_byte_identical_and_retains_operational_tables() {
    let env = setup_env();
    let (id_a, cmd_a) = entity_cmd(
        KnowledgeEntityKind::Person,
        "Grace Hopper",
        vec!["Hopper"],
        "Compiler pioneer.",
    );
    let (id_b, cmd_b) = entity_cmd(
        KnowledgeEntityKind::Concept,
        "COBOL",
        vec![],
        "Business language.",
    );
    let edge_id = deterministic_knowledge_edge_id(KnowledgeRelation::RelatedTo, &id_a, &id_b);
    let anchor = make_anchor(
        "stream-op-1",
        "stream:op1",
        0,
        0,
        0,
        "Grace Hopper invented compiler tools.",
    );

    env.store
        .commit_events(
            EventActor::User,
            &[
                ingest_stream_cmd(
                    "stream-op-1",
                    "Compiler History",
                    "Grace Hopper pioneered machine-independent programming languages and compiler verification.",
                    BASE_TS,
                ),
                cmd_a,
                cmd_b,
                DomainCommand::UpsertKnowledgeEdge {
                    id: edge_id,
                    relation: KnowledgeRelation::RelatedTo,
                    from_entity_id: id_a.clone(),
                    to_entity_id: id_b.clone(),
                    strength_milli: 950,
                    evidence: vec![anchor.clone()],
                },
                DomainCommand::SaveSynthesisNote {
                    id: "note-op-1".to_owned(),
                    title: "Compilers Overview".to_owned(),
                    note_kind: SynthesisNoteKind::ThesisCard,
                    markdown: "Hopper championed readable compilers.".to_owned(),
                    entity_ids: vec![id_a, id_b],
                    anchors: vec![anchor],
                    provenance: None,
                },
            ],
        )
        .expect("seed domain events");

    let view = FencedStoreView::new(&env.store);
    // Populate local operational tables: agent_threads, daily_digests, plugin_capability_audit.
    let (thread, _) = view
        .save_agent_turn(
            None,
            Some("stream-op-1"),
            "Compiler Thread",
            ContextPurpose::SpoilerSafeChat,
            "fp-rebuild-test",
            Some("local_deterministic"),
            None,
            "Who pioneered compilers?",
            "Grace Hopper pioneered compiler tools.",
            &[],
        )
        .expect("save agent thread");
    let digest = generate_daily_digest(
        &view,
        &env.ai,
        &env.vault,
        false,
        &GenerateDailyDigestRequest {
            digest_date: Some("2026-12-08".to_owned()),
            force: true,
            provider_id: None,
        },
    )
    .await
    .expect("generate daily digest");
    let audit = view
        .append_plugin_audit(
            "audit_test_plugin",
            "read_fenced_context",
            PluginAuditDecision::Deny,
            "missing_grant",
            None,
        )
        .expect("append plugin audit");

    let before_proj = projection_snapshot_json(&view);
    env.store
        .rebuild_projections()
        .expect("rebuild_projections");
    let after_proj = projection_snapshot_json(&view);

    assert_eq!(
        before_proj.0, after_proj.0,
        "knowledge_entities must be 100% byte-for-byte equal across rebuild_projections()"
    );
    assert_eq!(
        before_proj.1, after_proj.1,
        "knowledge_edges must be 100% byte-for-byte equal across rebuild_projections()"
    );
    assert_eq!(
        before_proj.2, after_proj.2,
        "synthesis_notes must be 100% byte-for-byte equal across rebuild_projections()"
    );

    // Operational tables MUST survive rebuild intact.
    let threads_after = view
        .list_agent_threads(None)
        .expect("threads after rebuild");
    assert!(threads_after.iter().any(|t| t.id == thread.id));
    let digest_after = view
        .get_daily_digest_by_date(&digest.digest_date)
        .expect("digest after rebuild")
        .expect("digest must survive rebuild");
    assert_eq!(digest_after.id, digest.id);
    assert_eq!(digest_after.markdown, digest.markdown);
    let audits_after = view
        .list_plugin_audit(Some("audit_test_plugin"), 10)
        .expect("audit after rebuild");
    assert!(audits_after.iter().any(|entry| entry.id == audit.id));
}

#[tokio::test]
async fn daily_digest_cites_unread_streams_excludes_nocursor_books_and_enforces_cloud_egress() {
    let env = setup_env();
    let mut cmds = vec![ingest_stream_cmd(
        "stream-digest-1",
        "Distributed Storage Brief",
        "Cheshire County engineers confirm event-sourced SQLite stores guarantee deterministic offline rebuilds across devices. Local verification prevents silent projection drift.",
        BASE_TS,
    )];
    // Unread book with NO cursor (`AnchorState::NoCursor`) — must contribute 0 spans/bytes!
    cmds.extend(two_chapter_book_cmds(
        "book-unread-nocursor",
        "rev-nocursor",
        "Secret Unopened Novel",
        &format!("Opening chapter contains {UNREAD_NOCURSOR_CANARY} which must stay sealed."),
        "Second unread chapter.",
        BASE_TS + 100,
    ));
    // Active book with cursor on Ch.0 — Ch.0 visible, Ch.1 canary & unread proper noun ("Cheshire")
    // blocked for the book itself without cross-blocking unrelated RSS item `stream-digest-1`!
    cmds.extend(two_chapter_book_cmds(
        "book-active-1",
        "rev-active",
        "Active Study Guide",
        "Visible chapter zero explains deterministic B-tree checkpoints.",
        &format!(
            "Unread chapter one hides {UNREAD_ACTIVE_CH1_CANARY} and Cheshire behind the fence. Cheshire appears twice."
        ),
        BASE_TS + 200,
    ));
    env.store
        .commit_events(EventActor::User, &cmds)
        .expect("seed digest docs");

    env.store
        .commit_events(
            EventActor::User,
            &[DomainCommand::SetDocumentState {
                document_id: "book-active-1".to_owned(),
                is_read: None,
                is_starred: None,
                read_later: None,
                progress_observed_at: Some(BASE_TS + 300),
                cursor: Some(ReadingCursor {
                    chapter_index: 0,
                    block_index: 0,
                    sentence_index: 0,
                    scroll_ratio: 0.2,
                    media_position_ms: None,
                    revision_id: Some("rev-active".to_owned()),
                }),
                rule_id: None,
            }],
        )
        .expect("set cursor on active book");

    let view = FencedStoreView::new(&env.store);
    let digest = generate_daily_digest(
        &view,
        &env.ai,
        &env.vault,
        false,
        &GenerateDailyDigestRequest {
            digest_date: Some("2026-12-08".to_owned()),
            force: true,
            provider_id: None,
        },
    )
    .await
    .expect("generate local daily digest");

    assert!(digest.unread_stream_count >= 1);
    assert_eq!(digest.fenced_book_count, 1);
    let has_stream_citation = digest.statements.iter().any(|stmt| {
        stmt.anchors
            .iter()
            .any(|a| a.document_id == "stream-digest-1" && a.chapter_index == 0)
            && stmt.text.contains("[stream-digest-1#0:")
    });
    assert!(
        has_stream_citation,
        "daily digest must include cited unread stream sentence [stream-digest-1#0:b:s]: {:?}",
        digest.statements
    );
    assert!(
        digest.markdown.contains("Cheshire"),
        "per-document guard isolation must retain unrelated RSS noun 'Cheshire' in digest markdown"
    );
    assert!(
        !digest.markdown.contains(UNREAD_NOCURSOR_CANARY),
        "unread NoCursor book leaked into daily digest markdown"
    );
    assert!(
        !digest.markdown.contains("Secret Unopened Novel"),
        "unread NoCursor book title leaked into daily digest"
    );
    assert!(
        digest.statements.iter().all(|stmt| stmt
            .anchors
            .iter()
            .all(|a| a.document_id != "book-unread-nocursor")),
        "unread NoCursor book must produce zero digest statements"
    );
    assert!(
        !digest.markdown.contains(UNREAD_ACTIVE_CH1_CANARY),
        "unread Ch.1 of active book leaked into daily digest"
    );

    // Cloud egress grant enforcement: configure an OpenAiCompatible provider with NO grants.
    let provider = view
        .upsert_ai_provider(
            &env.vault,
            false,
            &UpsertAiProviderRequest {
                id: Some("cloud-egress-test".to_owned()),
                name: "Cloud Test Provider".to_owned(),
                kind: AiProviderKind::OpenAiCompatible,
                endpoint_url: Some("https://api.example.com/v1/chat/completions".to_owned()),
                model: Some("gpt-test".to_owned()),
                api_key: Some("sk-dummy-never-transmitted".to_owned()),
                allow_private_endpoint: false,
                enabled: true,
                max_context_chars: Some(16_384),
            },
        )
        .expect("register cloud provider");
    assert!(provider.kind.requires_egress_grant());
    assert!(view
        .check_egress_allowed(&provider.id, Some("stream-digest-1"), true)
        .expect("check ungranted egress")
        .is_none());

    // Without grants, `generate_daily_digest` filters out every document (0 remote egress attempts!).
    let cloud_digest = generate_daily_digest(
        &view,
        &env.ai,
        &env.vault,
        false,
        &GenerateDailyDigestRequest {
            digest_date: Some("2026-12-09".to_owned()),
            force: true,
            provider_id: Some(provider.id.clone()),
        },
    )
    .await
    .expect("cloud digest with zero grants succeeds empty without transmitting");
    assert_eq!(cloud_digest.unread_stream_count, 0);
    assert_eq!(cloud_digest.fenced_book_count, 0);
    assert!(cloud_digest.statements.is_empty());

    // Granting egress strictly for `stream-digest-1` allows only that doc, never ungranted books.
    let grant = view
        .upsert_ai_egress_grant(&UpsertAiEgressGrantRequest {
            provider_id: provider.id.clone(),
            scope_kind: EgressScopeKind::Document,
            scope_id: Some("stream-digest-1".to_owned()),
            allow_metadata: true,
            allow_body: true,
            expires_in_hours: Some(24),
        })
        .expect("grant single-doc egress");
    assert_eq!(
        view.check_egress_allowed(&provider.id, Some("stream-digest-1"), true)
            .expect("check granted doc"),
        Some(grant.grant_id)
    );
    assert!(view
        .check_egress_allowed(&provider.id, Some("book-active-1"), true)
        .expect("check ungranted book")
        .is_none());
}

#[tokio::test]
async fn obsidian_export_idempotence_user_section_preservation_and_conflicts() {
    let env = setup_env();
    let (_, cmd_ada) = entity_cmd(
        KnowledgeEntityKind::Person,
        "Ada Lovelace",
        vec!["Augusta Ada"],
        "Initial managed description v1.",
    );
    let (_, cmd_manual) = entity_cmd(
        KnowledgeEntityKind::Concept,
        "Manual Note",
        vec![],
        "Entity colliding with a pre-existing non-Lumi markdown note.",
    );
    env.store
        .commit_events(EventActor::User, &[cmd_ada])
        .expect("seed Ada entity");

    let view = FencedStoreView::new(&env.store);
    let _ = generate_daily_digest(
        &view,
        &env.ai,
        &env.vault,
        false,
        &GenerateDailyDigestRequest {
            digest_date: Some("2026-12-08".to_owned()),
            force: true,
            provider_id: None,
        },
    )
    .await
    .expect("seed digest");

    let req = SynthesisExportRequest {
        format: ExportTargetKind::ObsidianVault,
        include_digests: true,
        overwrite_conflicts: false,
    };

    // Deterministic ZIP export: twice-run byte equality and exact match to `render_export_bundle`.
    let bundle = render_export_bundle(&view, &req).expect("render_export_bundle");
    let zip_a = render_export_zip(&view, &req).expect("render_export_zip 1");
    let zip_b = render_export_zip(&view, &req).expect("render_export_zip 2");
    assert_eq!(zip_a, zip_b, "render_export_zip must be byte-deterministic");
    let mut archive = ZipArchive::new(Cursor::new(&zip_a)).expect("open zip");
    assert_eq!(archive.len(), bundle.files.len());
    for file in &bundle.files {
        let mut entry = archive.by_name(&file.rel_path).expect("zip entry exists");
        let mut buf = String::new();
        entry.read_to_string(&mut buf).expect("read zip utf8");
        assert_eq!(buf, file.content);
    }

    // Directory export: first write creates all files; second write is 100% byte-idempotent.
    let export_dir = tempdir().expect("export tempdir");
    let run1 = export_to_directory(&view, export_dir.path(), &req).expect("first export");
    assert_eq!(run1.written_files, bundle.files.len());
    assert_eq!(run1.skipped_unchanged, 0);
    assert!(run1.conflicts.is_empty());

    let run2 = export_to_directory(&view, export_dir.path(), &req).expect("second export");
    assert_eq!(run2.skipped_unchanged, bundle.files.len());
    assert_eq!(run2.written_files, 0);
    assert!(run2.conflicts.is_empty());

    // Add user YAML frontmatter key + handwritten paragraph outside managed block.
    let ada_rel = bundle
        .files
        .iter()
        .find(|f| f.rel_path.starts_with("entities/") && f.content.contains("Ada Lovelace"))
        .expect("Ada export file")
        .rel_path
        .clone();
    let ada_path = export_dir.path().join(&ada_rel);
    let orig = fs::read_to_string(&ada_path).expect("read exported Ada file");
    let custom_yaml = "cssclasses: [\"my-custom-note\"]";
    let custom_section =
        "\n## Personal Notes\n\nMy handwritten reflection stays untouched across re-exports.\n";
    let with_user_edits = orig.replacen(
        "\n---\n<!-- LUMI:MANAGED:BEGIN",
        &format!("\n{custom_yaml}\n---\n<!-- LUMI:MANAGED:BEGIN"),
        1,
    ) + custom_section;
    fs::write(&ada_path, &with_user_edits).expect("write user additions");

    // Update Ada's managed description in the event log and re-export.
    let (_, cmd_ada_v2) = entity_cmd(
        KnowledgeEntityKind::Person,
        "Ada Lovelace",
        vec!["Augusta Ada"],
        "Updated managed description v2.",
    );
    env.store
        .commit_events(EventActor::User, &[cmd_ada_v2])
        .expect("update Ada description");

    let run3 = export_to_directory(&view, export_dir.path(), &req).expect("third export");
    assert!(
        run3.conflicts.is_empty(),
        "outside-block edits must merge cleanly: {:?}",
        run3.conflicts
    );
    assert!(run3.preserved_user_sections >= 1);
    assert!(run3.written_files >= 1);

    let merged_text = fs::read_to_string(&ada_path).expect("read merged Ada file");
    assert!(
        merged_text.contains(custom_yaml),
        "user YAML key lost:\n{merged_text}"
    );
    assert!(
        merged_text.contains("## Personal Notes"),
        "user heading lost:\n{merged_text}"
    );
    assert!(
        merged_text.contains("My handwritten reflection stays untouched across re-exports."),
        "user paragraph lost:\n{merged_text}"
    );
    assert!(
        merged_text.contains("Updated managed description v2."),
        "managed block failed to refresh:\n{merged_text}"
    );
    assert!(!merged_text.contains("Initial managed description v1."));

    // Edit *inside* the managed block -> `UserModified` conflict + `.lumi-new.md` sidecar, original untouched!
    let tampered = merged_text.replace(
        "Updated managed description v2.",
        "User directly edited INSIDE managed block!",
    );
    assert_ne!(tampered, merged_text);
    fs::write(&ada_path, &tampered).expect("tamper inside managed block");

    let run4 = export_to_directory(&view, export_dir.path(), &req).expect("fourth export");
    let modified_conflict = run4
        .conflicts
        .iter()
        .find(|c| c.rel_path == ada_rel)
        .expect("expected UserModified conflict");
    assert_eq!(modified_conflict.kind, ExportConflictKind::UserModified);
    let sidecar_rel = modified_conflict
        .sidecar_path
        .as_deref()
        .expect("UserModified must emit sidecar path");
    assert!(
        sidecar_rel.ends_with(".lumi-new.md"),
        "expected .lumi-new.md sidecar, got {sidecar_rel}"
    );
    let sidecar_text =
        fs::read_to_string(export_dir.path().join(sidecar_rel)).expect("read sidecar");
    assert!(sidecar_text.contains("Updated managed description v2."));
    assert_eq!(
        fs::read_to_string(&ada_path).expect("read untouched tampered file"),
        tampered,
        "UserModified conflict must NEVER overwrite the user's file"
    );

    // Pre-existing non-Lumi `.md` file -> `NotLumiOwned` conflict, untouched, no overwrite!
    let non_lumi_rel = "entities/Manual Note.md";
    let non_lumi_path = export_dir.path().join(non_lumi_rel);
    let non_lumi_body = "# Pre-existing User Note\n\nOwned exclusively by the user.\n";
    fs::write(&non_lumi_path, non_lumi_body).expect("write non-Lumi markdown file");
    env.store
        .commit_events(EventActor::User, &[cmd_manual])
        .expect("seed colliding Manual Note entity");

    let run5 = export_to_directory(&view, export_dir.path(), &req).expect("fifth export");
    let unowned = run5
        .conflicts
        .iter()
        .find(|c| c.rel_path == non_lumi_rel)
        .expect("expected NotLumiOwned conflict");
    assert_eq!(unowned.kind, ExportConflictKind::NotLumiOwned);
    assert!(unowned.sidecar_path.is_none());
    assert_eq!(
        fs::read_to_string(&non_lumi_path).expect("read non-Lumi file"),
        non_lumi_body,
        "NotLumiOwned conflict must refuse to touch pre-existing non-Lumi markdown file"
    );
}
