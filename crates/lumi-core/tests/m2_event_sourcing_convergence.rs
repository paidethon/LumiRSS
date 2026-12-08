//! Event-sourced convergence, honest reading clocks, forward-compatible commands,
//! and keyset pagination for the M2 projections.
//!
//! Competing capture rules, filter rules, and per-document view overrides converge
//! on the total order `(hlc_ts, event_id)`, including equal clocks. Read, star,
//! read-later, reading cursors, annotations, sources, subscriptions, and document
//! ingests converge when their clocks are strictly ordered: those projections keep
//! the latest arrival when `hlc_ts` ties, so the permutations below give each of
//! those races a single winning clock. Foreign keys on subscriptions, documents,
//! states, and annotations are satisfied by an identical scaffold applied before
//! the permuted conflict log, which is what makes a single-pass import accept
//! every event in every order.

use std::collections::HashSet;

use lumi_core::db::open_wal_connection;
use lumi_core::db::user::SyncPeerRecord;
use lumi_core::intelligence::compute_document_simhash;
use lumi_core::models::{
    DocumentKind, DocumentStreamQuery, DocumentView, DomainCommand, DomainEvent, EventActor,
    FilterCondition, FilterField, FilterMatchMode, FilterOperator, FilterRuleActions, FilterScope,
    MediaAttachment, MediaKind, ReadingCursor, SiteCaptureRule, SourceFetchStatus, SourceKind,
    StreamFilterKind, StreamSortMode, ViewMode,
};
use lumi_core::UserStore;
use tempfile::tempdir;

const H_PREFIX_SRC_WEB: i64 = 1_700_000_000_100;
const H_PREFIX_SRC_RSS: i64 = 1_700_000_000_110;
const H_DOC_MAIN_CREATED: i64 = 1_700_000_000_200;
const H_DOC_ROOT_CREATED: i64 = 1_700_000_000_210;
const H_DOC_CHILD_CREATED: i64 = 1_700_000_000_220;
const H_PREFIX_SUB_WEB: i64 = 1_700_000_000_300;
const H_PREFIX_SUB_RSS: i64 = 1_700_000_000_310;
const H_PREFIX_SUB_ALT: i64 = 1_700_000_000_320;
const H_ANN_CREATED: i64 = 1_700_000_000_400;
const H_RULE_KEEP_CREATED: i64 = 1_700_000_000_500;

const H_CONFLICT: i64 = 1_700_000_100_000;
const H_SRC_WEB_WIN: i64 = H_CONFLICT + 30;
const H_SRC_RSS_WIN: i64 = H_CONFLICT + 31;
const H_SUB_ALT: i64 = H_CONFLICT + 45;
const H_SUB_WEB_WIN: i64 = H_CONFLICT + 60;
const H_SUB_RSS_WIN: i64 = H_CONFLICT + 70;
const H_VIEW_LOW: i64 = H_CONFLICT + 110;
const H_VIEW_TIE: i64 = H_CONFLICT + 120;
const H_INGEST_FINAL: i64 = H_CONFLICT + 140;
const H_READ_WIN: i64 = H_CONFLICT + 180;
const H_STAR_WIN: i64 = H_CONFLICT + 181;
const H_LATER_WIN: i64 = H_CONFLICT + 200;
const H_PROGRESS_WIN: i64 = H_CONFLICT + 230;
const H_ANN_WIN: i64 = H_CONFLICT + 260;
const H_CAP_TIE: i64 = H_CONFLICT + 300;
const H_CAP_RSS_TIE: i64 = H_CONFLICT + 310;
const H_RULE_KEEP_WIN: i64 = H_CONFLICT + 340;
const H_RULE_TIE: i64 = H_CONFLICT + 350;
const H_RULE_GONE: i64 = H_CONFLICT + 360;
const H_RULE_STAY: i64 = H_CONFLICT + 370;
const H_DOC_EXTRA: i64 = H_CONFLICT + 400;
const H_DOC_CHILD: i64 = H_CONFLICT + 410;

const OBSERVED_AT: i64 = 50_000;
const PUB_MAIN_FINAL: i64 = 6_600_000;
const PUB_CHILD_FINAL: i64 = 4_200_000;
const PUB_ROOT: i64 = 4_000_000;
const PUB_EXTRA: i64 = 7_700_000;
const MAIN_URL: &str = "https://alpha.example.com/essays/main";
const MAIN_TITLE: &str = "Main essay final";
const MAIN_BODY: &str = "Final body sentence one. Final body sentence two.";
const MAIN_SUMMARY: &str = "Final summary after view override";
const FINAL_AUDIO: &str = "https://cdn.example.com/main-final.mp3";
const SHUFFLE_SEED: u64 = 0x4C55_4D49_0000_0001;

const ALPHA: usize = 0;
const BETA: usize = 1;
const GAMMA: usize = 2;

#[test]
fn out_of_order_peer_permutations_converge_and_survive_rebuild() {
    let scaffold = scaffold_events();
    let conflicts = conflict_events();
    assert_unique_ids(&scaffold);
    assert_unique_ids(
        &conflicts
            .iter()
            .map(|item| item.event.clone())
            .collect::<Vec<_>>(),
    );

    let chronological = sort_chrono(&conflicts);
    let reversed = {
        let mut events = chronological.clone();
        events.reverse();
        events
    };
    let interleaved = interleave(&conflicts);
    let shuffled = shuffle(chronological.clone(), SHUFFLE_SEED);
    let orders = [chronological, reversed, interleaved, shuffled];
    let order_ids: Vec<Vec<String>> = orders.iter().map(|v| id_order(v)).collect();
    assert_ne!(order_ids[0], order_ids[1], "reverse order must differ");
    assert_ne!(order_ids[0], order_ids[2], "interleave must differ");
    assert_ne!(order_ids[0], order_ids[3], "shuffle must differ");
    for ids in &order_ids {
        assert_eq!(ids.len(), order_ids[0].len());
        let left: HashSet<&String> = ids.iter().collect();
        let right: HashSet<&String> = order_ids[0].iter().collect();
        assert_eq!(left, right);
    }

    let dir = tempdir().unwrap();
    let stores: Vec<UserStore> = (0..4)
        .map(|index| {
            UserStore::open_empty(dir.path().join(format!("converge-{index}.sqlite"))).unwrap()
        })
        .collect();

    for (store, order) in stores.iter().zip(orders.iter()) {
        import_exact(store, &scaffold);
        import_exact(store, order);
    }

    let mut snapshots = Vec::new();
    for store in &stores {
        assert_winners(store);
        snapshots.push(serde_json::to_value(store.snapshot().unwrap()).unwrap());
    }
    for snapshot in snapshots.iter().skip(1) {
        assert_eq!(&snapshots[0], snapshot, "permuted imports diverged");
    }

    let paged: Vec<Vec<String>> = stores
        .iter()
        .map(|store| {
            hit_ids(&collect_stream(
                store,
                &DocumentStreamQuery {
                    sort_mode: StreamSortMode::Chronological,
                    collapse_stories: false,
                    ..DocumentStreamQuery::default()
                },
                2,
            ))
        })
        .collect();
    for page in paged.iter().skip(1) {
        assert_eq!(&paged[0], page, "stream pages diverged across permutations");
    }

    let again = stores[0].apply_remote_events(&orders[0]).unwrap();
    assert_eq!(again.accepted, 0);
    assert!(again.rejected.is_empty(), "{:?}", again.rejected);
    assert_eq!(
        serde_json::to_value(stores[0].snapshot().unwrap()).unwrap(),
        snapshots[0]
    );

    for (store, before) in stores.iter().zip(snapshots.iter()) {
        store.rebuild_projections().unwrap();
        let after = serde_json::to_value(store.snapshot().unwrap()).unwrap();
        assert_eq!(
            &after, before,
            "rebuild_projections changed a converged snapshot"
        );
        assert_winners(store);
        store.rebuild_projections().unwrap();
        assert_eq!(
            serde_json::to_value(store.snapshot().unwrap()).unwrap(),
            after
        );
    }
}

#[test]
fn reading_progress_keeps_unread_and_estimated_published_at_is_stable() {
    let dir = tempdir().unwrap();
    let store = UserStore::open_empty(dir.path().join("reading.sqlite")).unwrap();
    let progress_body = "Progress stays unread while the cursor moves.";
    import_exact(
        &store,
        &[
            ev(
                "read-src",
                1_700_000_000_000,
                source_cmd(
                    "src-capture",
                    SourceKind::WebCapture,
                    "Capture Desk",
                    Some("https://capture.example.com/"),
                    Some("https://capture.example.com/list"),
                ),
            ),
            ev(
                "read-doc",
                1_700_000_000_100,
                ingest(DocSpec {
                    id: "doc-progress",
                    source_id: "src-capture",
                    title: "Playback",
                    author: None,
                    summary: "A long recording.",
                    body: progress_body,
                    canonical_url: Some("https://capture.example.com/playback"),
                    published_at: 2_000_000,
                    estimated: Some(false),
                    attachments: None,
                    thread_parent_id: None,
                }),
            ),
            ev(
                "read-cursor",
                1_700_000_000_200,
                state(
                    "doc-progress",
                    None,
                    None,
                    None,
                    Some(1_700_000_000_200),
                    Some(ReadingCursor {
                        chapter_index: 1,
                        block_index: 4,
                        sentence_index: 2,
                        scroll_ratio: 0.95,
                        media_position_ms: Some(185_000),
                        revision_id: None,
                    }),
                ),
            ),
        ],
    );

    let progress = must_doc(&store, "doc-progress");
    assert!(
        !progress.state.is_read,
        "opening via progress must not mark read"
    );
    assert!(!progress.state.is_starred);
    assert!(progress.state.read_later_at.is_none());
    assert_eq!(progress.state.progress_observed_at, Some(1_700_000_000_200));
    let cursor = progress.state.cursor.expect("cursor");
    assert_eq!(cursor.media_position_ms, Some(185_000));
    assert_eq!(cursor.scroll_ratio, 0.95);
    assert_eq!(cursor.chapter_index, 1);

    import_exact(
        &store,
        &[ev(
            "dated-1",
            1_700_000_000_300,
            ingest(DocSpec {
                id: "doc-dated",
                source_id: "src-capture",
                title: "Undated capture",
                author: Some("Scanner"),
                summary: "Estimated first",
                body: "Estimated first body.",
                canonical_url: Some("https://capture.example.com/dated"),
                published_at: 1_000_000,
                estimated: Some(true),
                attachments: None,
                thread_parent_id: None,
            }),
        )],
    );
    assert_eq!(must_doc(&store, "doc-dated").published_at, 1_000_000);
    assert_eq!(estimated_flag(&store, "doc-dated"), 1);

    import_exact(
        &store,
        &[ev(
            "dated-2",
            1_700_000_000_400,
            ingest(DocSpec {
                id: "doc-dated",
                source_id: "src-capture",
                title: "Undated capture",
                author: Some("Scanner"),
                summary: "Estimated recapture",
                body: "Estimated recapture body.",
                canonical_url: Some("https://capture.example.com/dated"),
                published_at: 9_000_000,
                estimated: Some(true),
                attachments: Some(vec![image(
                    "https://cdn.example.com/recapture.jpg",
                    "Recapture still",
                )]),
                thread_parent_id: None,
            }),
        )],
    );
    let pinned = must_doc(&store, "doc-dated");
    assert_eq!(
        pinned.published_at, 1_000_000,
        "estimated re-capture must not jump published_at to 9000000"
    );
    assert_eq!(pinned.summary, "Estimated recapture");
    let pinned_media = pinned.attachments.expect("recapture attachments");
    assert_eq!(pinned_media.len(), 1);
    assert_eq!(pinned_media[0].url, "https://cdn.example.com/recapture.jpg");
    assert_eq!(estimated_flag(&store, "doc-dated"), 1);
    assert!(!pinned.state.is_read);

    import_exact(
        &store,
        &[ev(
            "dated-3",
            1_700_000_000_500,
            ingest(DocSpec {
                id: "doc-dated",
                source_id: "src-capture",
                title: "Undated capture",
                author: Some("Upstream"),
                summary: "Authoritative upstream",
                body: "Authoritative upstream body.",
                canonical_url: Some("https://capture.example.com/dated"),
                published_at: 1_500_000,
                estimated: Some(false),
                attachments: Some(vec![audio(
                    "https://cdn.example.com/authoritative.mp3",
                    "Authoritative audio",
                )]),
                thread_parent_id: None,
            }),
        )],
    );
    let upgraded = must_doc(&store, "doc-dated");
    assert_eq!(upgraded.published_at, 1_500_000);
    assert_eq!(upgraded.summary, "Authoritative upstream");
    assert_eq!(upgraded.author.as_deref(), Some("Upstream"));
    let upgraded_media = upgraded.attachments.expect("authoritative attachments");
    assert_eq!(
        upgraded_media[0].url,
        "https://cdn.example.com/authoritative.mp3"
    );
    assert_eq!(estimated_flag(&store, "doc-dated"), 0);
    assert!(!must_doc(&store, "doc-progress").state.is_read);

    store.rebuild_projections().unwrap();
    let progress_after = must_doc(&store, "doc-progress");
    assert!(!progress_after.state.is_read);
    assert_eq!(
        progress_after
            .state
            .cursor
            .as_ref()
            .expect("cursor")
            .media_position_ms,
        Some(185_000)
    );
    assert_eq!(
        progress_after
            .state
            .cursor
            .as_ref()
            .expect("cursor")
            .scroll_ratio,
        0.95
    );
    let dated_after = must_doc(&store, "doc-dated");
    assert_eq!(dated_after.published_at, 1_500_000);
    assert_eq!(dated_after.summary, "Authoritative upstream");
    assert_eq!(estimated_flag(&store, "doc-dated"), 0);
    assert!(!dated_after.state.is_read);
}

#[test]
fn unknown_domain_command_and_operational_watermarks_survive_rebuild() {
    let dir = tempdir().unwrap();
    let store = UserStore::open_empty(dir.path().join("forward.sqlite")).unwrap();
    let command: DomainCommand =
        serde_json::from_str(r#"{"op":"upsert_bookshelf_cfi","book_id":"b1"}"#).unwrap();
    assert!(matches!(command, DomainCommand::Unknown));

    import_exact(
        &store,
        &[
            ev(
                "fwd-src",
                1_700_000_000_000,
                source_cmd(
                    "src-forward",
                    SourceKind::Rss,
                    "Forward Feed",
                    Some("https://feeds.example.com/"),
                    Some("https://feeds.example.com/forward.xml"),
                ),
            ),
            ev(
                "fwd-doc",
                1_700_000_000_100,
                ingest(DocSpec {
                    id: "doc-forward",
                    source_id: "src-forward",
                    title: "Forward item",
                    author: None,
                    summary: "Known projection.",
                    body: "Known projection body.",
                    canonical_url: Some("https://feeds.example.com/item"),
                    published_at: 3_000_000,
                    estimated: Some(false),
                    attachments: None,
                    thread_parent_id: None,
                }),
            ),
        ],
    );

    store
        .record_feed_not_modified(
            "src-forward",
            "https://feeds.example.com/forward.xml",
            "https://cdn.example.com/forward.xml",
            Some(r#"W/"m2-304""#),
            Some("Mon, 01 Jan 2024 00:00:00 GMT"),
            1_710_000_000_000,
            900_000,
        )
        .unwrap();
    store
        .save_sync_peer_config(
            "peer-lumid",
            "https://sync.example.com/lumid",
            Some("user-remote-1"),
            Some("alpha"),
            true,
        )
        .unwrap();
    store
        .reset_sync_cursors_for_epoch("peer-lumid", "epoch-77")
        .unwrap();
    store
        .advance_sync_push_cursor("peer-lumid", 42, 99, Some("epoch-77"))
        .unwrap();

    let fetch_before = fetch_status(&store);
    let peer_before = store.read_sync_peer("peer-lumid").unwrap().expect("peer");
    assert_eq!(fetch_before.last_http_status, Some(304));
    assert_eq!(fetch_before.etag.as_deref(), Some(r#"W/"m2-304""#));
    assert_eq!(
        fetch_before.last_modified.as_deref(),
        Some("Mon, 01 Jan 2024 00:00:00 GMT")
    );
    assert_eq!(
        fetch_before.effective_url.as_deref(),
        Some("https://cdn.example.com/forward.xml")
    );
    assert_eq!(fetch_before.consecutive_failures, 0);
    assert!(fetch_before.last_error.is_none());
    assert!(fetch_before.backoff_until.is_none());
    assert_eq!(fetch_before.last_fetched_at, Some(1_710_000_000_000));
    assert!(fetch_before.next_poll_at.is_some());
    assert_peer(
        &peer_before,
        "https://sync.example.com/lumid",
        42,
        Some(99),
        Some("epoch-77"),
    );

    let unknown: DomainEvent = serde_json::from_str(
        r#"{"seq":0,"event_id":"future-bookshelf-cfi","hlc_ts":1700000000000,"actor":"sync","command":{"op":"upsert_bookshelf_cfi","book_id":"b1"}}"#,
    )
    .unwrap();
    assert!(matches!(unknown.command, DomainCommand::Unknown));
    let batch = vec![
        ev(
            "fwd-rule",
            1_700_000_000_300,
            filter_upsert("rule-forward", "Forward rule", 4),
        ),
        unknown,
        ev(
            "fwd-star",
            1_700_000_000_400,
            state("doc-forward", None, Some(true), None, None, None),
        ),
    ];
    let imported = store.apply_remote_events(&batch).unwrap();
    assert_eq!(imported.accepted + imported.rejected.len(), batch.len());
    assert!(
        imported
            .rejected
            .iter()
            .all(|rejected| rejected.event_id == "future-bookshelf-cfi"),
        "unknown command aborted known events: {:?}",
        imported.rejected
    );

    let starred = must_doc(&store, "doc-forward");
    assert!(starred.state.is_starred);
    assert!(!starred.state.is_read);
    assert_eq!(starred.title, "Forward item");
    assert!(store
        .list_filter_rules()
        .unwrap()
        .iter()
        .any(|rule| rule.id == "rule-forward" && rule.name == "Forward rule"));
    assert_eq!(fetch_status(&store), fetch_before);
    assert_peer_record(
        &store.read_sync_peer("peer-lumid").unwrap().expect("peer"),
        &peer_before,
    );

    let head_before = store.head_seq().unwrap();
    store.rebuild_projections().unwrap();
    assert_eq!(store.head_seq().unwrap(), head_before);
    let starred_after = must_doc(&store, "doc-forward");
    assert!(starred_after.state.is_starred);
    assert!(!starred_after.state.is_read);
    assert_eq!(starred_after.summary, "Known projection.");
    assert!(store
        .list_filter_rules()
        .unwrap()
        .iter()
        .any(|rule| rule.id == "rule-forward"));
    assert_eq!(fetch_status(&store), fetch_before);
    assert_peer_record(
        &store.read_sync_peer("peer-lumid").unwrap().expect("peer"),
        &peer_before,
    );

    store.rebuild_projections().unwrap();
    assert_eq!(fetch_status(&store), fetch_before);
    assert_peer_record(
        &store.read_sync_peer("peer-lumid").unwrap().expect("peer"),
        &peer_before,
    );
    assert!(!must_doc(&store, "doc-forward").state.is_read);
}

#[test]
fn keyset_pages_cover_each_of_1200_documents_once() {
    let dir = tempdir().unwrap();
    let store = UserStore::open_empty(dir.path().join("pages.sqlite")).unwrap();
    let mut commands = Vec::with_capacity(2500);
    commands.push(source_cmd(
        "src-shared",
        SourceKind::Rss,
        "Shared Desk",
        Some("https://shared.example.com/"),
        Some("https://shared.example.com/feed.xml"),
    ));
    commands.push(source_cmd(
        "src-alpha",
        SourceKind::Atom,
        "Alpha Notes",
        Some("https://alpha.example.com/"),
        Some("https://alpha.example.com/feed.xml"),
    ));
    commands.push(source_cmd(
        "src-beta",
        SourceKind::JsonFeed,
        "Beta Wire",
        Some("https://beta.example.com/"),
        Some("https://beta.example.com/feed.json"),
    ));
    commands.push(source_cmd(
        "src-media",
        SourceKind::WebCapture,
        "Media Hour",
        Some("https://media.example.com/"),
        Some("https://media.example.com/list"),
    ));
    commands.push(subscribe(
        "sub-shared-atlas",
        "src-shared",
        "Atlas",
        ViewMode::Article,
        0,
    ));
    commands.push(subscribe(
        "sub-shared-beacon",
        "src-shared",
        "Beacon",
        ViewMode::Gallery,
        10,
    ));
    commands.push(subscribe(
        "sub-alpha",
        "src-alpha",
        "Atlas",
        ViewMode::Article,
        0,
    ));
    commands.push(subscribe(
        "sub-beta",
        "src-beta",
        "Beacon",
        ViewMode::Article,
        0,
    ));
    commands.push(subscribe(
        "sub-media",
        "src-media",
        "Studio",
        ViewMode::Media,
        0,
    ));

    let mut user_commands = Vec::new();
    for index in 0..1200 {
        let id = doc_id(index);
        let source_id = source_of(index);
        commands.push(ingest(DocSpec {
            id: &id,
            source_id,
            title: &format!("Story {index:04}"),
            author: None,
            summary: &format!("Summary {index:04}"),
            body: &format!("Body {index:04} for the keyset stream."),
            canonical_url: Some(&format!("https://example.com/items/{index}")),
            published_at: published_at_for(index),
            estimated: Some(false),
            attachments: None,
            thread_parent_id: None,
        }));
        commands.push(state(
            &id,
            Some(index % 17 == 0),
            Some(index % 19 == 0),
            Some(index % 23 == 0),
            None,
            None,
        ));
        if index % 29 == 0 {
            user_commands.push(DomainCommand::PromoteToLibrary { document_id: id });
        }
        if matches!(index, 5..=7) {
            commands.push(view_mode(&doc_id(index), ViewMode::Gallery));
        } else if index == 960 {
            commands.push(view_mode(&doc_id(index), ViewMode::Article));
        }
    }

    for chunk in commands.chunks(400) {
        store.commit_events(EventActor::Scheduler, chunk).unwrap();
    }
    store
        .commit_events(EventActor::User, &user_commands)
        .unwrap();

    let snap = store.snapshot().unwrap();
    assert_eq!(snap.documents.len(), 1200);
    let shared_subs: Vec<_> = snap
        .subscriptions
        .iter()
        .filter(|sub| sub.source_id == "src-shared")
        .collect();
    assert_eq!(shared_subs.len(), 2);
    assert!(shared_subs
        .iter()
        .all(|sub| !sub.is_paused && !sub.is_muted));
    assert_ne!(shared_subs[0].folder, shared_subs[1].folder);

    let all = collect_stream(
        &store,
        &DocumentStreamQuery {
            sort_mode: StreamSortMode::Chronological,
            collapse_stories: false,
            ..DocumentStreamQuery::default()
        },
        37,
    );
    assert_eq!(all.len(), 1200);
    assert_eq!(all[0].total_was, 1200);
    assert_strictly_decreasing(&all);
    let mut expected_all: HashSet<String> = (0..1200).map(doc_id).collect();
    for hit in &all {
        assert!(
            expected_all.remove(&hit.id),
            "duplicate or unexpected id {}",
            hit.id
        );
    }
    assert!(
        expected_all.is_empty(),
        "skipped {} documents",
        expected_all.len()
    );
    assert_eq!(
        all.iter()
            .filter(|hit| hit.source_id.as_deref() == Some("src-shared"))
            .count(),
        240
    );
    assert_eq!(all[0].id, "d1199");
    assert_eq!(all[36].id, "d1163");
    assert_eq!(all[37].id, "d1162");
    assert_eq!(all[36].published_at, all[37].published_at);
    assert_eq!(all[0].published_at, all[59].published_at);
    assert_eq!(all[59].id, "d1140");
    assert_eq!(all[60].id, "d1139");
    assert!(all[59].published_at > all[60].published_at);
    let tie_group: Vec<_> = all
        .iter()
        .filter(|hit| hit.published_at == published_at_for(180))
        .map(|hit| hit.id.as_str())
        .collect();
    assert_eq!(tie_group.len(), 60);
    for pair in tie_group.windows(2) {
        assert!(pair[0] > pair[1]);
    }

    let atlas_sub = collect_stream(
        &store,
        &DocumentStreamQuery {
            subscription_id: Some("sub-shared-atlas".into()),
            sort_mode: StreamSortMode::Chronological,
            collapse_stories: false,
            ..DocumentStreamQuery::default()
        },
        37,
    );
    let beacon_sub = collect_stream(
        &store,
        &DocumentStreamQuery {
            subscription_id: Some("sub-shared-beacon".into()),
            sort_mode: StreamSortMode::Chronological,
            collapse_stories: false,
            ..DocumentStreamQuery::default()
        },
        37,
    );
    assert_eq!(atlas_sub.len(), 240);
    assert_eq!(hit_ids(&atlas_sub), hit_ids(&beacon_sub));
    assert!(atlas_sub
        .iter()
        .all(|hit| hit.source_id.as_deref() == Some("src-shared")));
    assert_strictly_decreasing(&atlas_sub);

    assert_query_ids(
        &store,
        DocumentStreamQuery {
            folder: Some("Atlas".into()),
            sort_mode: StreamSortMode::Chronological,
            collapse_stories: false,
            ..DocumentStreamQuery::default()
        },
        expected_where(|index| matches!(source_of(index), "src-shared" | "src-alpha")),
        600,
    );
    assert_query_ids(
        &store,
        DocumentStreamQuery {
            folder: Some("Beacon".into()),
            sort_mode: StreamSortMode::Chronological,
            collapse_stories: false,
            ..DocumentStreamQuery::default()
        },
        expected_where(|index| matches!(source_of(index), "src-shared" | "src-beta")),
        600,
    );
    assert_query_ids(
        &store,
        DocumentStreamQuery {
            folder: Some("Studio".into()),
            sort_mode: StreamSortMode::Chronological,
            collapse_stories: false,
            ..DocumentStreamQuery::default()
        },
        expected_where(|index| source_of(index) == "src-media"),
        240,
    );
    assert_query_ids(
        &store,
        DocumentStreamQuery {
            view_mode: Some(ViewMode::Article),
            sort_mode: StreamSortMode::Chronological,
            collapse_stories: false,
            ..DocumentStreamQuery::default()
        },
        expected_where(|index| expected_view(index) == ViewMode::Article),
        958,
    );
    assert_query_ids(
        &store,
        DocumentStreamQuery {
            view_mode: Some(ViewMode::Gallery),
            sort_mode: StreamSortMode::Chronological,
            collapse_stories: false,
            ..DocumentStreamQuery::default()
        },
        expected_where(|index| expected_view(index) == ViewMode::Gallery),
        3,
    );
    assert_query_ids(
        &store,
        DocumentStreamQuery {
            view_mode: Some(ViewMode::Media),
            sort_mode: StreamSortMode::Chronological,
            collapse_stories: false,
            ..DocumentStreamQuery::default()
        },
        expected_where(|index| expected_view(index) == ViewMode::Media),
        239,
    );
    assert_query_ids(
        &store,
        DocumentStreamQuery {
            view_mode: Some(ViewMode::Social),
            sort_mode: StreamSortMode::Chronological,
            collapse_stories: false,
            ..DocumentStreamQuery::default()
        },
        HashSet::new(),
        0,
    );
    assert_query_ids(
        &store,
        DocumentStreamQuery {
            filter: StreamFilterKind::Unread,
            sort_mode: StreamSortMode::Chronological,
            collapse_stories: false,
            ..DocumentStreamQuery::default()
        },
        expected_where(|index| index % 17 != 0),
        1129,
    );
    assert_query_ids(
        &store,
        DocumentStreamQuery {
            filter: StreamFilterKind::Starred,
            sort_mode: StreamSortMode::Chronological,
            collapse_stories: false,
            ..DocumentStreamQuery::default()
        },
        expected_where(|index| index % 19 == 0),
        64,
    );
    assert_query_ids(
        &store,
        DocumentStreamQuery {
            filter: StreamFilterKind::ReadLater,
            sort_mode: StreamSortMode::Chronological,
            collapse_stories: false,
            ..DocumentStreamQuery::default()
        },
        expected_where(|index| index % 23 == 0),
        53,
    );
    assert_query_ids(
        &store,
        DocumentStreamQuery {
            filter: StreamFilterKind::Library,
            sort_mode: StreamSortMode::Chronological,
            collapse_stories: false,
            ..DocumentStreamQuery::default()
        },
        expected_where(|index| index % 29 == 0),
        42,
    );
}

struct RemoteEvent {
    peer: usize,
    event: DomainEvent,
}

struct DocSpec<'a> {
    id: &'a str,
    source_id: &'a str,
    title: &'a str,
    author: Option<&'a str>,
    summary: &'a str,
    body: &'a str,
    canonical_url: Option<&'a str>,
    published_at: i64,
    estimated: Option<bool>,
    attachments: Option<Vec<MediaAttachment>>,
    thread_parent_id: Option<&'a str>,
}

struct Hit {
    id: String,
    published_at: i64,
    source_id: Option<String>,
    total_was: usize,
}

fn scaffold_events() -> Vec<DomainEvent> {
    vec![
        ev(
            "p-src-web",
            H_PREFIX_SRC_WEB,
            source_cmd(
                "src-web",
                SourceKind::WebCapture,
                "Web Capture Seed",
                Some("https://alpha.example.com/"),
                Some("https://alpha.example.com/list"),
            ),
        ),
        ev(
            "p-src-rss",
            H_PREFIX_SRC_RSS,
            source_cmd(
                "src-rss",
                SourceKind::Rss,
                "RSS Seed",
                Some("https://wire.example.com/"),
                Some("https://wire.example.com/feed.xml"),
            ),
        ),
        ev(
            "p-doc-main",
            H_DOC_MAIN_CREATED,
            ingest(DocSpec {
                id: "doc-main",
                source_id: "src-web",
                title: "Main essay seed",
                author: Some("Seed"),
                summary: "Seed summary",
                body: "Seed body.",
                canonical_url: Some(MAIN_URL),
                published_at: 5_000_000,
                estimated: Some(true),
                attachments: None,
                thread_parent_id: None,
            }),
        ),
        ev(
            "p-doc-root",
            H_DOC_ROOT_CREATED,
            ingest(DocSpec {
                id: "doc-root",
                source_id: "src-rss",
                title: "Thread root",
                author: None,
                summary: "Root summary",
                body: "Root body.",
                canonical_url: Some("https://wire.example.com/root"),
                published_at: PUB_ROOT,
                estimated: Some(false),
                attachments: None,
                thread_parent_id: None,
            }),
        ),
        ev(
            "p-doc-child",
            H_DOC_CHILD_CREATED,
            ingest(DocSpec {
                id: "doc-child",
                source_id: "src-rss",
                title: "Thread child",
                author: None,
                summary: "Child seed",
                body: "Child seed body.",
                canonical_url: Some("https://wire.example.com/child"),
                published_at: 4_100_000,
                estimated: Some(false),
                attachments: None,
                thread_parent_id: Some("doc-root"),
            }),
        ),
        ev(
            "p-sub-web",
            H_PREFIX_SUB_WEB,
            subscribe("sub-web", "src-web", "Atlas", ViewMode::Article, 1),
        ),
        ev(
            "p-sub-rss",
            H_PREFIX_SUB_RSS,
            subscribe("sub-rss", "src-rss", "Inbox", ViewMode::Media, 1),
        ),
        ev(
            "p-sub-alt",
            H_PREFIX_SUB_ALT,
            subscribe("sub-web-alt", "src-web", "Staging", ViewMode::Article, 7),
        ),
        ev(
            "p-ann",
            H_ANN_CREATED,
            annotation("ann-main", "doc-main", "seed note", "amber", 0, 0, 0, 0),
        ),
        ev(
            "p-rule-keep",
            H_RULE_KEEP_CREATED,
            filter_upsert("rule-keep", "Seed keep", 1),
        ),
    ]
}

fn conflict_events() -> Vec<RemoteEvent> {
    let mut events = Vec::with_capacity(80);
    events.push(remote(
        ALPHA,
        "pa-src-web",
        H_CONFLICT + 10,
        source_cmd(
            "src-web",
            SourceKind::WebCapture,
            "Web Capture Alpha Draft",
            Some("https://alpha.example.com/"),
            Some("https://alpha.example.com/draft"),
        ),
    ));
    events.push(remote(
        GAMMA,
        "pg-src-web",
        H_CONFLICT + 20,
        source_cmd(
            "src-web",
            SourceKind::Rss,
            "Web Capture Gamma Draft",
            Some("https://gamma.example.com/"),
            Some("https://gamma.example.com/feed.xml"),
        ),
    ));
    events.push(remote(
        BETA,
        "pb-src-web",
        H_SRC_WEB_WIN,
        source_cmd(
            "src-web",
            SourceKind::WebCapture,
            "Web Capture Beta Wins",
            Some("https://beta.example.com/"),
            Some("https://beta.example.com/list"),
        ),
    ));
    events.push(remote(
        ALPHA,
        "pa-src-rss",
        H_CONFLICT + 11,
        source_cmd(
            "src-rss",
            SourceKind::Rss,
            "RSS Alpha Draft",
            Some("https://alpha.example.com/rss"),
            Some("https://alpha.example.com/rss.xml"),
        ),
    ));
    events.push(remote(
        BETA,
        "pb-src-rss",
        H_CONFLICT + 21,
        source_cmd(
            "src-rss",
            SourceKind::Atom,
            "RSS Beta Draft",
            Some("https://beta.example.com/rss"),
            Some("https://beta.example.com/rss.xml"),
        ),
    ));
    events.push(remote(
        GAMMA,
        "pg-src-rss",
        H_SRC_RSS_WIN,
        source_cmd(
            "src-rss",
            SourceKind::Rss,
            "RSS Gamma Wins",
            Some("https://gamma.example.com/rss"),
            Some("https://gamma.example.com/rss.xml"),
        ),
    ));
    events.push(remote(
        ALPHA,
        "pa-sub-web",
        H_CONFLICT + 40,
        subscribe("sub-web", "src-web", "Atlas", ViewMode::Gallery, 5),
    ));
    events.push(remote(
        GAMMA,
        "pg-sub-web",
        H_CONFLICT + 50,
        subscribe("sub-web", "src-web", "Hold", ViewMode::Social, 8),
    ));
    events.push(remote(
        BETA,
        "pb-sub-web",
        H_SUB_WEB_WIN,
        DomainCommand::UpsertSubscription {
            id: "sub-web".into(),
            source_id: "src-web".into(),
            folder: "Field".into(),
            title_override: Some("Field desk".into()),
            view_mode: ViewMode::Briefing,
            is_muted: false,
            is_paused: false,
            sort_order: 3,
        },
    ));
    events.push(remote(
        GAMMA,
        "pg-sub-rss",
        H_CONFLICT + 51,
        DomainCommand::UpsertSubscription {
            id: "sub-rss".into(),
            source_id: "src-rss".into(),
            folder: "Hold".into(),
            title_override: None,
            view_mode: ViewMode::Social,
            is_muted: false,
            is_paused: true,
            sort_order: 9,
        },
    ));
    events.push(remote(
        ALPHA,
        "pa-sub-rss",
        H_SUB_RSS_WIN,
        DomainCommand::UpsertSubscription {
            id: "sub-rss".into(),
            source_id: "src-rss".into(),
            folder: "Wire".into(),
            title_override: Some("Wire desk".into()),
            view_mode: ViewMode::Article,
            is_muted: false,
            is_paused: false,
            sort_order: 4,
        },
    ));
    events.push(remote(
        GAMMA,
        "pg-sub-alt",
        H_SUB_ALT,
        DomainCommand::UpsertSubscription {
            id: "sub-web-alt".into(),
            source_id: "src-web".into(),
            folder: "Beacon".into(),
            title_override: Some("Beacon desk".into()),
            view_mode: ViewMode::Social,
            is_muted: false,
            is_paused: false,
            sort_order: 2,
        },
    ));
    events.push(remote(
        ALPHA,
        "pa-doc-main",
        H_CONFLICT + 80,
        ingest(DocSpec {
            id: "doc-main",
            source_id: "src-web",
            title: "Main essay alpha",
            author: Some("Alpha"),
            summary: "alpha draft summary",
            body: "Alpha draft body.",
            canonical_url: Some("https://alpha.example.com/draft"),
            published_at: 8_000_000,
            estimated: Some(true),
            attachments: Some(vec![image(
                "https://cdn.example.com/main-alpha.jpg",
                "Alpha still",
            )]),
            thread_parent_id: None,
        }),
    ));
    events.push(remote(
        GAMMA,
        "pg-doc-main",
        H_CONFLICT + 90,
        ingest(DocSpec {
            id: "doc-main",
            source_id: "src-web",
            title: "Main essay gamma",
            author: Some("Gamma"),
            summary: "gamma draft summary",
            body: "Gamma draft body.",
            canonical_url: Some("https://gamma.example.com/draft"),
            published_at: 9_000_000,
            estimated: Some(true),
            attachments: None,
            thread_parent_id: Some("doc-child"),
        }),
    ));
    events.push(remote(
        BETA,
        "pb-doc-main",
        H_CONFLICT + 100,
        ingest(DocSpec {
            id: "doc-main",
            source_id: "src-web",
            title: "Main essay beta",
            author: Some("Beta"),
            summary: "beta draft summary",
            body: "Beta draft body.",
            canonical_url: Some("https://beta.example.com/draft"),
            published_at: 6_500_000,
            estimated: Some(false),
            attachments: Some(vec![audio(
                "https://cdn.example.com/main-beta.mp3",
                "Beta cut",
            )]),
            thread_parent_id: Some("doc-root"),
        }),
    ));
    events.push(remote(
        GAMMA,
        "pg-doc-final",
        H_INGEST_FINAL,
        ingest(DocSpec {
            id: "doc-main",
            source_id: "src-web",
            title: MAIN_TITLE,
            author: Some("Ada Peer"),
            summary: MAIN_SUMMARY,
            body: MAIN_BODY,
            canonical_url: Some("https://beta.example.com/final"),
            published_at: PUB_MAIN_FINAL,
            estimated: Some(false),
            attachments: Some(vec![audio(FINAL_AUDIO, "Final cut")]),
            thread_parent_id: Some("doc-root"),
        }),
    ));
    events.push(remote(
        ALPHA,
        "a-view-low",
        H_VIEW_LOW,
        view_mode("doc-main", ViewMode::Article),
    ));
    events.push(remote(
        ALPHA,
        "a-view-main",
        H_VIEW_TIE,
        view_mode("doc-main", ViewMode::Gallery),
    ));
    events.push(remote(
        GAMMA,
        "g-view-main",
        H_VIEW_TIE,
        view_mode("doc-main", ViewMode::Social),
    ));
    events.push(remote(
        BETA,
        "m-view-main",
        H_VIEW_TIE,
        view_mode("doc-main", ViewMode::Media),
    ));
    events.push(remote(
        ALPHA,
        "pa-read",
        H_CONFLICT + 150,
        state("doc-main", Some(true), None, None, None, None),
    ));
    events.push(remote(
        GAMMA,
        "pg-read",
        H_CONFLICT + 160,
        state("doc-main", Some(true), None, None, None, None),
    ));
    events.push(remote(
        BETA,
        "pb-read",
        H_READ_WIN,
        state("doc-main", Some(false), None, None, None, None),
    ));
    events.push(remote(
        ALPHA,
        "pa-star",
        H_CONFLICT + 151,
        state("doc-main", None, Some(false), None, None, None),
    ));
    events.push(remote(
        BETA,
        "pb-star",
        H_CONFLICT + 170,
        state("doc-main", None, Some(false), None, None, None),
    ));
    events.push(remote(
        GAMMA,
        "pg-star",
        H_STAR_WIN,
        state("doc-main", None, Some(true), None, None, None),
    ));
    events.push(remote(
        ALPHA,
        "pa-later",
        H_CONFLICT + 152,
        state("doc-main", None, None, Some(false), None, None),
    ));
    events.push(remote(
        BETA,
        "pb-later",
        H_CONFLICT + 190,
        state("doc-main", None, None, Some(false), None, None),
    ));
    events.push(remote(
        GAMMA,
        "pg-later",
        H_LATER_WIN,
        state("doc-main", None, None, Some(true), None, None),
    ));
    events.push(remote(
        ALPHA,
        "pa-cursor",
        H_CONFLICT + 210,
        state(
            "doc-main",
            None,
            None,
            None,
            Some(OBSERVED_AT),
            Some(media_cursor(1, 0.10, 10_000)),
        ),
    ));
    events.push(remote(
        GAMMA,
        "pg-cursor",
        H_CONFLICT + 220,
        state(
            "doc-main",
            None,
            None,
            None,
            Some(OBSERVED_AT),
            Some(media_cursor(2, 0.40, 90_000)),
        ),
    ));
    events.push(remote(
        BETA,
        "pb-cursor",
        H_PROGRESS_WIN,
        state(
            "doc-main",
            None,
            None,
            None,
            Some(OBSERVED_AT),
            Some(media_cursor(3, 0.95, 185_000)),
        ),
    ));
    events.push(remote(
        ALPHA,
        "pa-ann",
        H_CONFLICT + 240,
        annotation("ann-main", "doc-main", "alpha note", "yellow", 1, 1, 1, 2),
    ));
    events.push(remote(
        GAMMA,
        "pg-ann",
        H_CONFLICT + 250,
        annotation("ann-main", "doc-main", "gamma note", "blue", 1, 2, 1, 3),
    ));
    events.push(remote(
        BETA,
        "pb-ann",
        H_ANN_WIN,
        annotation(
            "ann-main",
            "doc-main",
            "beta note wins",
            "green",
            2,
            0,
            2,
            1,
        ),
    ));
    events.push(remote(
        ALPHA,
        "a-cap-web",
        H_CAP_TIE,
        capture_cmd(
            "src-web",
            "https://capture.example.com/alpha",
            ".card-alpha",
            None,
        ),
    ));
    events.push(remote(
        GAMMA,
        "g-cap-web",
        H_CAP_TIE,
        capture_cmd(
            "src-web",
            "https://capture.example.com/gamma",
            ".card-gamma",
            Some("cat-g"),
        ),
    ));
    events.push(remote(
        BETA,
        "m-cap-web",
        H_CAP_TIE,
        capture_cmd(
            "src-web",
            "https://capture.example.com/winner",
            ".card-winner",
            Some("cat-m"),
        ),
    ));
    events.push(remote(
        ALPHA,
        "a-cap-rss",
        H_CAP_RSS_TIE,
        capture_cmd(
            "src-rss",
            "https://capture.example.com/rss",
            ".rss-row",
            None,
        ),
    ));
    events.push(remote(
        GAMMA,
        "z-cap-rss",
        H_CAP_RSS_TIE,
        DomainCommand::DeleteSourceCaptureRule {
            source_id: "src-rss".into(),
        },
    ));
    events.push(remote(
        ALPHA,
        "pa-rule-keep",
        H_CONFLICT + 320,
        filter_upsert("rule-keep", "Keep alpha", 1),
    ));
    events.push(remote(
        GAMMA,
        "pg-rule-keep",
        H_CONFLICT + 330,
        filter_upsert("rule-keep", "Keep gamma", 3),
    ));
    events.push(remote(
        BETA,
        "pb-rule-keep",
        H_RULE_KEEP_WIN,
        filter_upsert("rule-keep", "Keep beta wins", 8),
    ));
    events.push(remote(
        ALPHA,
        "a-rule-tie",
        H_RULE_TIE,
        filter_upsert("rule-tie", "Tie alpha", 1),
    ));
    events.push(remote(
        GAMMA,
        "g-rule-tie",
        H_RULE_TIE,
        filter_upsert("rule-tie", "Tie gamma", 2),
    ));
    events.push(remote(
        BETA,
        "m-rule-tie",
        H_RULE_TIE,
        filter_upsert("rule-tie", "Tie media wins", 4),
    ));
    events.push(remote(
        ALPHA,
        "a-rule-gone",
        H_RULE_GONE,
        filter_upsert("rule-gone", "Should vanish", 5),
    ));
    events.push(remote(
        GAMMA,
        "z-rule-gone",
        H_RULE_GONE,
        DomainCommand::DeleteFilterRule {
            id: "rule-gone".into(),
        },
    ));
    events.push(remote(
        ALPHA,
        "a-rule-stay",
        H_RULE_STAY,
        DomainCommand::DeleteFilterRule {
            id: "rule-stay".into(),
        },
    ));
    events.push(remote(
        BETA,
        "z-rule-stay",
        H_RULE_STAY,
        filter_upsert("rule-stay", "Stay wins", 6),
    ));
    events.push(remote(
        ALPHA,
        "pa-doc-extra",
        H_DOC_EXTRA,
        ingest(DocSpec {
            id: "doc-extra",
            source_id: "src-rss",
            title: "Extra dispatch",
            author: Some("Desk"),
            summary: "extra",
            body: "Extra dispatch body.",
            canonical_url: Some("https://wire.example.com/extra"),
            published_at: PUB_EXTRA,
            estimated: Some(false),
            attachments: None,
            thread_parent_id: None,
        }),
    ));
    events.push(remote(
        BETA,
        "pb-doc-child",
        H_DOC_CHILD,
        ingest(DocSpec {
            id: "doc-child",
            source_id: "src-rss",
            title: "Thread child",
            author: None,
            summary: "Child reply final",
            body: "Child reply final body.",
            canonical_url: Some("https://wire.example.com/child"),
            published_at: PUB_CHILD_FINAL,
            estimated: Some(false),
            attachments: None,
            thread_parent_id: Some("doc-root"),
        }),
    ));
    events.push(remote(
        GAMMA,
        "pg-promote",
        H_CONFLICT + 420,
        DomainCommand::PromoteToLibrary {
            document_id: "doc-root".into(),
        },
    ));
    events
}

fn assert_winners(store: &UserStore) {
    let snap = store.snapshot().unwrap();
    let web = snap
        .sources
        .iter()
        .find(|source| source.id == "src-web")
        .expect("src-web");
    assert_eq!(web.kind, SourceKind::WebCapture);
    assert_eq!(web.title, "Web Capture Beta Wins");
    assert_eq!(web.site_url.as_deref(), Some("https://beta.example.com/"));
    assert_eq!(
        web.feed_url.as_deref(),
        Some("https://beta.example.com/list")
    );
    assert_eq!(web.updated_at, H_SRC_WEB_WIN);
    let rss = snap
        .sources
        .iter()
        .find(|source| source.id == "src-rss")
        .expect("src-rss");
    assert_eq!(rss.kind, SourceKind::Rss);
    assert_eq!(rss.title, "RSS Gamma Wins");
    assert_eq!(rss.updated_at, H_SRC_RSS_WIN);

    let sub_web = find_sub(&snap.subscriptions, "sub-web");
    assert_eq!(sub_web.folder, "Field");
    assert_eq!(sub_web.view_mode, ViewMode::Briefing);
    assert_eq!(sub_web.sort_order, 3);
    assert_eq!(sub_web.title_override.as_deref(), Some("Field desk"));
    assert!(!sub_web.is_muted);
    assert!(!sub_web.is_paused);
    assert_eq!(sub_web.updated_at, H_SUB_WEB_WIN);
    let sub_rss = find_sub(&snap.subscriptions, "sub-rss");
    assert_eq!(sub_rss.folder, "Wire");
    assert_eq!(sub_rss.view_mode, ViewMode::Article);
    assert_eq!(sub_rss.sort_order, 4);
    assert!(!sub_rss.is_paused);
    assert_eq!(sub_rss.updated_at, H_SUB_RSS_WIN);
    let sub_alt = find_sub(&snap.subscriptions, "sub-web-alt");
    assert_eq!(sub_alt.folder, "Beacon");
    assert_eq!(sub_alt.view_mode, ViewMode::Social);
    assert_eq!(sub_alt.sort_order, 2);
    assert_eq!(sub_alt.updated_at, H_SUB_ALT);
    assert_eq!(
        snap.subscriptions
            .iter()
            .filter(|sub| sub.source_id == "src-web")
            .count(),
        2
    );

    let main = must_doc(store, "doc-main");
    assert_eq!(main.kind, DocumentKind::StreamItem);
    assert_eq!(main.canonical_url.as_deref(), Some(MAIN_URL));
    assert_eq!(main.title, MAIN_TITLE);
    assert_eq!(main.author.as_deref(), Some("Ada Peer"));
    assert_eq!(main.summary, MAIN_SUMMARY);
    assert_eq!(main.plain_text, MAIN_BODY);
    assert_eq!(main.published_at, PUB_MAIN_FINAL);
    assert_eq!(estimated_flag(store, "doc-main"), 0);
    assert!(!main.state.is_read);
    assert!(main.state.is_starred);
    assert_eq!(main.state.read_later_at, Some(H_LATER_WIN));
    assert_eq!(main.state.progress_observed_at, Some(OBSERVED_AT));
    assert_eq!(
        main.state
            .cursor
            .as_ref()
            .map(|cursor| cursor.media_position_ms),
        Some(Some(185_000))
    );
    assert_eq!(
        main.state.cursor.as_ref().map(|cursor| cursor.scroll_ratio),
        Some(0.95)
    );
    assert_eq!(
        main.state
            .cursor
            .as_ref()
            .map(|cursor| cursor.chapter_index),
        Some(3)
    );
    assert_eq!(main.view_mode_override, Some(ViewMode::Media));
    assert_eq!(main.thread_parent_id.as_deref(), Some("doc-root"));
    assert_eq!(main.thread_root_id.as_deref(), Some("doc-root"));
    let attachments = main.attachments.expect("final attachments");
    assert_eq!(attachments.len(), 1);
    assert_eq!(attachments[0].url, FINAL_AUDIO);
    assert_eq!(attachments[0].kind, MediaKind::Audio);
    assert_eq!(attachments[0].title.as_deref(), Some("Final cut"));
    let simhash = column_i64(
        store,
        "SELECT simhash FROM documents WHERE id = ?1",
        "doc-main",
    );
    let expected_hash = compute_document_simhash(MAIN_TITLE, MAIN_BODY);
    assert_eq!(simhash, i64::from_ne_bytes(expected_hash.to_ne_bytes()));

    let child = must_doc(store, "doc-child");
    assert_eq!(child.summary, "Child reply final");
    assert_eq!(child.published_at, PUB_CHILD_FINAL);
    assert_eq!(child.thread_parent_id.as_deref(), Some("doc-root"));
    assert_eq!(child.thread_root_id.as_deref(), Some("doc-root"));
    assert!(!child.state.is_read);
    let root = must_doc(store, "doc-root");
    assert_eq!(root.kind, DocumentKind::LibraryItem);
    assert_eq!(root.published_at, PUB_ROOT);
    assert!(!root.state.is_read);
    let extra = must_doc(store, "doc-extra");
    assert_eq!(extra.title, "Extra dispatch");
    assert_eq!(extra.published_at, PUB_EXTRA);
    assert_eq!(extra.source_id.as_deref(), Some("src-rss"));

    let capture = store.get_capture_rule("src-web").unwrap().expect("capture");
    assert_eq!(capture.rule.item_selector, ".card-winner");
    assert_eq!(capture.rule.list_url, "https://capture.example.com/winner");
    assert_eq!(capture.catalog_id.as_deref(), Some("cat-m"));
    assert_eq!(capture.updated_at, H_CAP_TIE);
    assert!(store.get_capture_rule("src-rss").unwrap().is_none());

    let rules = snap.filter_rules.expect("filter rules");
    assert!(rules.iter().all(|rule| rule.id != "rule-gone"));
    let keep = rules
        .iter()
        .find(|rule| rule.id == "rule-keep")
        .expect("keep");
    assert_eq!(keep.name, "Keep beta wins");
    assert_eq!(keep.priority, 8);
    assert_eq!(keep.created_at, H_RULE_KEEP_CREATED);
    assert_eq!(keep.updated_at, H_RULE_KEEP_WIN);
    let tie = rules
        .iter()
        .find(|rule| rule.id == "rule-tie")
        .expect("tie");
    assert_eq!(tie.name, "Tie media wins");
    assert_eq!(tie.priority, 4);
    assert_eq!(tie.created_at, H_RULE_TIE);
    assert_eq!(tie.updated_at, H_RULE_TIE);
    let stay = rules
        .iter()
        .find(|rule| rule.id == "rule-stay")
        .expect("stay");
    assert_eq!(stay.name, "Stay wins");
    assert_eq!(stay.priority, 6);
    assert_eq!(stay.created_at, H_RULE_STAY);
    assert_eq!(rules.len(), 3);

    let note = snap
        .annotations
        .iter()
        .find(|ann| ann.id == "ann-main")
        .expect("annotation");
    assert_eq!(note.note_text, "beta note wins");
    assert_eq!(note.color, "green");
    assert_eq!(note.created_at, H_ANN_CREATED);
    assert_eq!(note.updated_at, H_ANN_WIN);
    assert_eq!(note.chapter_index, 1);
    assert_eq!(note.start_block, 2);
    assert_eq!(note.start_sentence, 0);
    assert_eq!(note.end_block, 2);
    assert_eq!(note.end_sentence, 1);

    let all = collect_stream(
        store,
        &DocumentStreamQuery {
            sort_mode: StreamSortMode::Chronological,
            collapse_stories: false,
            ..DocumentStreamQuery::default()
        },
        2,
    );
    assert_eq!(
        hit_ids(&all),
        vec![
            "doc-extra".to_string(),
            "doc-main".to_string(),
            "doc-child".to_string(),
            "doc-root".to_string()
        ]
    );
    assert_strictly_decreasing(&all);
    assert_eq!(
        hit_ids(&collect_stream(
            store,
            &DocumentStreamQuery {
                filter: StreamFilterKind::Starred,
                sort_mode: StreamSortMode::Chronological,
                collapse_stories: false,
                ..DocumentStreamQuery::default()
            },
            2,
        )),
        vec!["doc-main".to_string()]
    );
    assert_eq!(
        hit_ids(&collect_stream(
            store,
            &DocumentStreamQuery {
                filter: StreamFilterKind::ReadLater,
                sort_mode: StreamSortMode::Chronological,
                collapse_stories: false,
                ..DocumentStreamQuery::default()
            },
            2,
        )),
        vec!["doc-main".to_string()]
    );
    assert_eq!(
        hit_ids(&collect_stream(
            store,
            &DocumentStreamQuery {
                filter: StreamFilterKind::Library,
                sort_mode: StreamSortMode::Chronological,
                collapse_stories: false,
                ..DocumentStreamQuery::default()
            },
            2,
        )),
        vec!["doc-root".to_string()]
    );
    assert_eq!(
        hit_ids(&collect_stream(
            store,
            &DocumentStreamQuery {
                filter: StreamFilterKind::Unread,
                sort_mode: StreamSortMode::Chronological,
                collapse_stories: false,
                ..DocumentStreamQuery::default()
            },
            2,
        ))
        .len(),
        4
    );
    assert_eq!(
        hit_ids(&collect_stream(
            store,
            &DocumentStreamQuery {
                view_mode: Some(ViewMode::Media),
                sort_mode: StreamSortMode::Chronological,
                collapse_stories: false,
                ..DocumentStreamQuery::default()
            },
            2,
        )),
        vec!["doc-main".to_string()]
    );
    let field = hit_ids(&collect_stream(
        store,
        &DocumentStreamQuery {
            folder: Some("Field".into()),
            sort_mode: StreamSortMode::Chronological,
            collapse_stories: false,
            ..DocumentStreamQuery::default()
        },
        2,
    ));
    let beacon = hit_ids(&collect_stream(
        store,
        &DocumentStreamQuery {
            folder: Some("Beacon".into()),
            sort_mode: StreamSortMode::Chronological,
            collapse_stories: false,
            ..DocumentStreamQuery::default()
        },
        2,
    ));
    assert_eq!(field, vec!["doc-main".to_string()]);
    assert_eq!(beacon, vec!["doc-main".to_string()]);
}

fn assert_query_ids(
    store: &UserStore,
    query: DocumentStreamQuery,
    expected: HashSet<String>,
    expected_len: usize,
) {
    assert_eq!(expected.len(), expected_len);
    let hits = collect_stream(store, &query, 37);
    assert_eq!(hits.len(), expected_len);
    assert_strictly_decreasing(&hits);
    let got: HashSet<String> = hits.iter().map(|hit| hit.id.clone()).collect();
    if got != expected {
        let missing: Vec<_> = expected.difference(&got).collect();
        let extra: Vec<_> = got.difference(&expected).collect();
        panic!("stream subset mismatch missing={missing:?} extra={extra:?}");
    }
}

fn collect_stream(store: &UserStore, base: &DocumentStreamQuery, limit: u32) -> Vec<Hit> {
    let mut cursor = None;
    let mut hits = Vec::new();
    let mut total = None;
    let mut finished = false;
    for _ in 0..80 {
        let page = store
            .query_document_stream(&DocumentStreamQuery {
                limit: Some(limit),
                cursor: cursor.clone(),
                ..base.clone()
            })
            .unwrap();
        match total {
            None => total = Some(page.total_matching),
            Some(expected) => assert_eq!(page.total_matching, expected),
        }
        if page.items.is_empty() {
            assert!(page.next_cursor.is_none(), "empty page returned a cursor");
            finished = true;
            break;
        }
        let page_total = page.total_matching;
        for item in page.items {
            hits.push(Hit {
                id: item.id,
                published_at: item.published_at,
                source_id: item.source_id,
                total_was: page_total,
            });
        }
        match page.next_cursor {
            Some(next) => cursor = Some(next),
            None => {
                finished = true;
                break;
            }
        }
    }
    assert!(finished, "keyset pagination did not terminate");
    assert_eq!(hits.len(), total.unwrap_or(0));
    hits
}

fn assert_strictly_decreasing(hits: &[Hit]) {
    for pair in hits.windows(2) {
        let left = (pair[0].published_at, pair[0].id.as_str());
        let right = (pair[1].published_at, pair[1].id.as_str());
        assert!(left > right, "stream order broke: {left:?} then {right:?}");
    }
}

fn hit_ids(hits: &[Hit]) -> Vec<String> {
    hits.iter().map(|hit| hit.id.clone()).collect()
}

fn import_exact(store: &UserStore, events: &[DomainEvent]) {
    let response = store.apply_remote_events(events).unwrap();
    assert!(
        response.rejected.is_empty(),
        "rejected {} events: {:?}",
        response.rejected.len(),
        response.rejected
    );
    assert_eq!(response.accepted, events.len());
}

fn assert_unique_ids(events: &[DomainEvent]) {
    let mut seen = HashSet::new();
    for event in events {
        assert!(
            event.event_id.len() <= 64 && !event.event_id.is_empty(),
            "bad event id {}",
            event.event_id
        );
        assert!(
            seen.insert(event.event_id.clone()),
            "duplicate event id {}",
            event.event_id
        );
    }
}

fn sort_chrono(events: &[RemoteEvent]) -> Vec<DomainEvent> {
    let mut cloned: Vec<DomainEvent> = events.iter().map(|item| item.event.clone()).collect();
    cloned.sort_by(|left, right| {
        (&left.hlc_ts, &left.event_id).cmp(&(&right.hlc_ts, &right.event_id))
    });
    cloned
}

fn interleave(events: &[RemoteEvent]) -> Vec<DomainEvent> {
    let mut buckets: [Vec<DomainEvent>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    for item in events {
        buckets[item.peer].push(item.event.clone());
    }
    for bucket in &mut buckets {
        bucket.sort_by(|left, right| {
            (&left.hlc_ts, &left.event_id).cmp(&(&right.hlc_ts, &right.event_id))
        });
    }
    let mut merged = Vec::with_capacity(events.len());
    let mut cursors = [0usize; 3];
    loop {
        let mut progressed = false;
        for peer in 0..3 {
            if cursors[peer] < buckets[peer].len() {
                merged.push(buckets[peer][cursors[peer]].clone());
                cursors[peer] += 1;
                progressed = true;
            }
        }
        if !progressed {
            break;
        }
    }
    assert_eq!(merged.len(), events.len());
    merged
}

fn shuffle(mut events: Vec<DomainEvent>, mut state: u64) -> Vec<DomainEvent> {
    if events.len() < 2 {
        return events;
    }
    for index in (1..events.len()).rev() {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        let span = u64::try_from(index).unwrap() + 1;
        let choice = usize::try_from(state % span).unwrap();
        events.swap(index, choice);
    }
    events
}

fn id_order(events: &[DomainEvent]) -> Vec<String> {
    events.iter().map(|event| event.event_id.clone()).collect()
}

fn ev(id: &str, hlc: i64, command: DomainCommand) -> DomainEvent {
    DomainEvent {
        seq: 0,
        event_id: id.to_string(),
        hlc_ts: hlc,
        actor: EventActor::Sync,
        command,
    }
}

fn remote(peer: usize, id: &str, hlc: i64, command: DomainCommand) -> RemoteEvent {
    assert!(peer < 3);
    RemoteEvent {
        peer,
        event: ev(id, hlc, command),
    }
}

fn source_cmd(
    id: &str,
    kind: SourceKind,
    title: &str,
    site_url: Option<&str>,
    feed_url: Option<&str>,
) -> DomainCommand {
    DomainCommand::UpsertSource {
        id: id.into(),
        kind,
        title: title.into(),
        site_url: site_url.map(str::to_string),
        feed_url: feed_url.map(str::to_string),
    }
}

fn subscribe(
    id: &str,
    source_id: &str,
    folder: &str,
    view_mode: ViewMode,
    sort_order: i32,
) -> DomainCommand {
    DomainCommand::UpsertSubscription {
        id: id.into(),
        source_id: source_id.into(),
        folder: folder.into(),
        title_override: None,
        view_mode,
        is_muted: false,
        is_paused: false,
        sort_order,
    }
}

fn ingest(spec: DocSpec<'_>) -> DomainCommand {
    DomainCommand::IngestDocument {
        id: spec.id.into(),
        source_id: Some(spec.source_id.into()),
        kind: DocumentKind::StreamItem,
        canonical_url: spec.canonical_url.map(str::to_string),
        title: spec.title.into(),
        author: spec.author.map(str::to_string),
        summary: spec.summary.into(),
        content_html: format!("<p>{}</p>", spec.body),
        plain_text: spec.body.into(),
        published_at: spec.published_at,
        published_at_estimated: spec.estimated,
        attachments: spec.attachments,
        thread_parent_id: spec.thread_parent_id.map(str::to_string),
    }
}

fn state(
    document_id: &str,
    is_read: Option<bool>,
    is_starred: Option<bool>,
    read_later: Option<bool>,
    progress_observed_at: Option<i64>,
    cursor: Option<ReadingCursor>,
) -> DomainCommand {
    DomainCommand::SetDocumentState {
        document_id: document_id.into(),
        is_read,
        is_starred,
        read_later,
        progress_observed_at,
        cursor,
        rule_id: None,
    }
}

fn view_mode(document_id: &str, mode: ViewMode) -> DomainCommand {
    DomainCommand::SetDocumentViewMode {
        document_id: document_id.into(),
        view_mode_override: Some(mode),
        rule_id: None,
    }
}

fn media_cursor(chapter: u32, scroll_ratio: f64, media_position_ms: u64) -> ReadingCursor {
    ReadingCursor {
        chapter_index: chapter,
        block_index: chapter,
        sentence_index: chapter,
        scroll_ratio,
        media_position_ms: Some(media_position_ms),
        revision_id: None,
    }
}

#[allow(clippy::too_many_arguments)]
fn annotation(
    id: &str,
    document_id: &str,
    note_text: &str,
    color: &str,
    start_block: u32,
    start_sentence: u32,
    end_block: u32,
    end_sentence: u32,
) -> DomainCommand {
    DomainCommand::SaveAnnotation {
        id: id.into(),
        document_id: document_id.into(),
        chapter_index: 1,
        start_block,
        start_sentence,
        end_block,
        end_sentence,
        quote_text: "Pinned quote".into(),
        note_text: note_text.into(),
        color: color.into(),
        revision_id: None,
    }
}

fn capture_cmd(
    source_id: &str,
    list_url: &str,
    item_selector: &str,
    catalog_id: Option<&str>,
) -> DomainCommand {
    DomainCommand::UpsertSourceCaptureRule {
        source_id: source_id.into(),
        rule: SiteCaptureRule {
            list_url: list_url.into(),
            item_selector: item_selector.into(),
            title_selector: None,
            title_attr: None,
            link_selector: None,
            link_attr: None,
            summary_selector: None,
            summary_attr: None,
            content_selector: None,
            author_selector: None,
            author_attr: None,
            published_selector: None,
            published_attr: None,
            image_selector: None,
            image_attr: None,
            media_selector: None,
            media_attr: None,
            thread_parent_selector: None,
            thread_parent_attr: None,
            use_json_ld: false,
            max_items: 30,
        },
        catalog_id: catalog_id.map(str::to_string),
    }
}

fn filter_upsert(id: &str, name: &str, priority: i32) -> DomainCommand {
    DomainCommand::UpsertFilterRule {
        id: id.into(),
        name: name.into(),
        enabled: true,
        priority,
        scope: FilterScope::All,
        match_mode: FilterMatchMode::All,
        conditions: vec![FilterCondition {
            field: FilterField::Title,
            operator: FilterOperator::Contains,
            value: "essay".into(),
            case_sensitive: false,
        }],
        actions: FilterRuleActions {
            mark_read: Some(false),
            star: None,
            read_later: None,
            override_view_mode: Some(ViewMode::Briefing),
        },
    }
}

fn image(url: &str, title: &str) -> MediaAttachment {
    MediaAttachment {
        url: url.into(),
        mime_type: Some("image/jpeg".into()),
        kind: MediaKind::Image,
        title: Some(title.into()),
        duration_secs: None,
        byte_length: Some(24_000),
        width: Some(640),
        height: Some(360),
        thumbnail_url: None,
    }
}

fn audio(url: &str, title: &str) -> MediaAttachment {
    MediaAttachment {
        url: url.into(),
        mime_type: Some("audio/mpeg".into()),
        kind: MediaKind::Audio,
        title: Some(title.into()),
        duration_secs: Some(1_860),
        byte_length: Some(4_000_000),
        width: None,
        height: None,
        thumbnail_url: Some("https://cdn.example.com/final.jpg".into()),
    }
}

fn must_doc(store: &UserStore, id: &str) -> DocumentView {
    store.get_document(id).unwrap().expect("document")
}

fn find_sub<'a>(
    subscriptions: &'a [lumi_core::models::Subscription],
    id: &str,
) -> &'a lumi_core::models::Subscription {
    subscriptions
        .iter()
        .find(|sub| sub.id == id)
        .expect("subscription")
}

fn column_i64(store: &UserStore, sql: &str, id: &str) -> i64 {
    let conn = open_wal_connection(store.path()).expect("reopen user db");
    conn.query_row(sql, [id], |row| row.get(0))
        .expect("read column")
}

fn estimated_flag(store: &UserStore, id: &str) -> i64 {
    column_i64(
        store,
        "SELECT published_at_estimated FROM documents WHERE id = ?1",
        id,
    )
}

fn fetch_status(store: &UserStore) -> SourceFetchStatus {
    let snap = store.snapshot().unwrap();
    let source = snap
        .sources
        .iter()
        .find(|item| item.id == "src-forward")
        .expect("src-forward");
    assert_eq!(source.etag.as_deref(), Some(r#"W/"m2-304""#));
    source.fetch_status.clone().expect("fetch status")
}

fn assert_peer(
    peer: &SyncPeerRecord,
    server_url: &str,
    last_pushed: i64,
    remote_head: Option<i64>,
    epoch: Option<&str>,
) {
    assert_eq!(peer.peer_key, "peer-lumid");
    assert!(peer.enabled);
    assert!(!peer.auth_paused);
    assert_eq!(peer.server_url, server_url);
    assert_eq!(peer.remote_user_id.as_deref(), Some("user-remote-1"));
    assert_eq!(peer.remote_username.as_deref(), Some("alpha"));
    assert_eq!(peer.remote_store_epoch.as_deref(), epoch);
    assert_eq!(peer.last_pulled_remote_seq, 0);
    assert_eq!(peer.last_pushed_local_seq, last_pushed);
    assert_eq!(peer.remote_head_seq, remote_head);
    assert_eq!(peer.consecutive_failures, 0);
    assert!(peer.last_error.is_none());
    assert!(peer.backoff_until.is_none());
}

fn assert_peer_record(actual: &SyncPeerRecord, expected: &SyncPeerRecord) {
    assert_eq!(actual.peer_key, expected.peer_key);
    assert_eq!(actual.enabled, expected.enabled);
    assert_eq!(actual.auth_paused, expected.auth_paused);
    assert_eq!(actual.server_url, expected.server_url);
    assert_eq!(actual.remote_user_id, expected.remote_user_id);
    assert_eq!(actual.remote_username, expected.remote_username);
    assert_eq!(actual.remote_store_epoch, expected.remote_store_epoch);
    assert_eq!(
        actual.last_pulled_remote_seq,
        expected.last_pulled_remote_seq
    );
    assert_eq!(actual.last_pushed_local_seq, expected.last_pushed_local_seq);
    assert_eq!(actual.remote_head_seq, expected.remote_head_seq);
    assert_eq!(actual.last_synced_at, expected.last_synced_at);
    assert_eq!(actual.backoff_until, expected.backoff_until);
    assert_eq!(actual.consecutive_failures, expected.consecutive_failures);
    assert_eq!(actual.last_error, expected.last_error);
}

fn doc_id(index: usize) -> String {
    format!("d{index:04}")
}

fn source_of(index: usize) -> &'static str {
    if index < 240 {
        "src-shared"
    } else if index < 600 {
        "src-alpha"
    } else if index < 960 {
        "src-beta"
    } else {
        "src-media"
    }
}

fn published_at_for(index: usize) -> i64 {
    let group = i64::try_from(index / 60).unwrap();
    10_000_000 + group * 60_000
}

fn expected_view(index: usize) -> ViewMode {
    if matches!(index, 5..=7) {
        ViewMode::Gallery
    } else if index <= 960 {
        ViewMode::Article
    } else {
        ViewMode::Media
    }
}

fn expected_where(predicate: impl Fn(usize) -> bool) -> HashSet<String> {
    (0..1200)
        .filter(|index| predicate(*index))
        .map(doc_id)
        .collect()
}
