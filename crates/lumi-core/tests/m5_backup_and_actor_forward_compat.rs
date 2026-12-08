#![forbid(unsafe_code)]

//! Milestone M5 adversarial red-team & forward-compatibility integration tests:
//! - Pillar 4 Online Hot Backup (`create_online_backup` & defensive `verify_backup`)
//! - Pillar 5.1 Lossless unknown `EventActor` preservation (`pull_events` + E2EE `LPK1` + rebuild)
//! - Pillar 5.3 Purely functional commutative `Annotation.revision_id` across all `3! = 6`
//!   arrival permutations, revision chapter shrink, quote deletion, and `rebuild_projections()`
//! - Pillar 5.4 Public-IP `Ollama` egress grant enforcement (`CapabilityBroker::invoke_llm`)

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use lumi_core::agent::{AiProviderService, FencedStoreView};
use lumi_core::backup::{create_online_backup, verify_backup, BACKUP_FORMAT_VERSION_V1};
use lumi_core::blobs::CasBlobStore;
use lumi_core::coordinates::{chapter_content_sha256, normalize_plain_text};
use lumi_core::e2ee::{
    compute_peer_hmac, open_lpk1_pack, seal_lpk1_pack, E2eePackPayload, E2eeVaultKeys,
    MASTER_KEY_LEN, PEER_ID_LEN, VAULT_ID_LEN,
};
use lumi_core::library::sanitize_book_chapter_html;
use lumi_core::models::{
    AiProviderKind, BackupManifestV1, Capability, CapabilityRequest, DocumentKind, DomainCommand,
    DomainEvent, EvaluatePluginRequest, EventActor, GrantPluginCapabilitiesRequest,
    InstallPluginRequest, LibraryFormat, PluginAuditDecision, PluginDomain, PluginManifestV1,
    PluginRuntime, ReadingCursor, UpsertAiProviderRequest,
};
use lumi_core::net::SsrfGuard;
use lumi_core::plugin::{
    evaluate_plugin, grant_plugin_capabilities, install_plugin, CapabilityBroker,
    PLUGIN_SCHEMA_VERSION,
};
use lumi_core::secrets::SecretVault;
use lumi_core::{ErrorCode, UserStore};
use rusqlite::{Connection, OpenFlags};
use serde_json::json;
use sha2::{Digest, Sha256};
use tempfile::tempdir;

const BASE_TS: i64 = 1_760_700_000_000;
const DUP_QUOTE: &str = "Alice opened the golden door.";

fn sha256_file(path: &Path) -> (String, u64) {
    let bytes = fs::read(path).expect("read file for sha256");
    let digest = hex::encode(Sha256::digest(&bytes));
    (digest, bytes.len() as u64)
}

fn copy_dir_recursive(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).expect("create copy dst dir");
    for entry in fs::read_dir(src).expect("read src dir") {
        let entry = entry.expect("dir entry");
        let ty = entry.file_type().expect("file type");
        let target = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_recursive(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).expect("copy file");
        }
    }
}

#[test]
fn online_hot_backup_and_defensive_verification_catch_corruption_triggers_and_traversal() {
    let dir = tempdir().expect("create temp dir");
    let db_path = dir.path().join("lumi.sqlite");
    let store = UserStore::open_empty(&db_path).expect("open live WAL store");
    let blobs = CasBlobStore::new(dir.path().join("blobs")).expect("open CAS blob store");

    let epub_bytes = b"PK\x03\x04-synthetic-epub-blob-payload-for-m5-hot-backup";
    let blob_meta = blobs
        .put_verified_bytes(&store, epub_bytes, "application/epub+zip")
        .expect("finalize CAS blob");

    let ch0 = normalize_plain_text("Chapter zero opening line inside live WAL database.");
    let ch1 = normalize_plain_text("Chapter one second line inside live WAL database.");
    store
        .commit_events(
            EventActor::User,
            &[
                DomainCommand::ImportLibraryDocument {
                    document_id: "backup-book-1".to_owned(),
                    source_id: None,
                    format: LibraryFormat::Epub,
                    title: "Backup Anthology".to_owned(),
                    author: Some("Archivist".to_owned()),
                    summary: "Multi-chapter book backed by CAS blob.".to_owned(),
                    published_at: BASE_TS,
                    blob_sha256: Some(blob_meta.sha256.clone()),
                    blob_mime: Some("application/epub+zip".to_owned()),
                    blob_bytes: Some(blob_meta.byte_length),
                    total_chapters: 2,
                    linear_chapters: 2,
                    toc: Vec::new(),
                    language: Some("en".to_owned()),
                    isbn: None,
                    publisher: None,
                    revision_id: "rev-backup-v1".to_owned(),
                },
                DomainCommand::AttachLibraryChapter {
                    document_id: "backup-book-1".to_owned(),
                    revision_id: "rev-backup-v1".to_owned(),
                    chapter_index: 0,
                    part_index: 0,
                    total_parts: 1,
                    title: "Ch 0".to_owned(),
                    content_html_part: format!("<p>{ch0}</p>"),
                    plain_text_part: ch0.clone(),
                    is_nonlinear: false,
                    source_href: Some("ch0.xhtml".to_owned()),
                    chapter_key: Some("ch0.xhtml".to_owned()),
                    expected_chapter_sha256: Some(chapter_content_sha256(&ch0)),
                    expected_char_count: Some(ch0.chars().count() as u32),
                },
                DomainCommand::AttachLibraryChapter {
                    document_id: "backup-book-1".to_owned(),
                    revision_id: "rev-backup-v1".to_owned(),
                    chapter_index: 1,
                    part_index: 0,
                    total_parts: 1,
                    title: "Ch 1".to_owned(),
                    content_html_part: format!("<p>{ch1}</p>"),
                    plain_text_part: ch1.clone(),
                    is_nonlinear: false,
                    source_href: Some("ch1.xhtml".to_owned()),
                    chapter_key: Some("ch1.xhtml".to_owned()),
                    expected_chapter_sha256: Some(chapter_content_sha256(&ch1)),
                    expected_char_count: Some(ch1.chars().count() as u32),
                },
            ],
        )
        .expect("commit multi-chapter book");

    let expected_epoch = store.store_epoch().expect("store_epoch");
    let expected_head = store.head_seq().expect("head_seq");

    // 1. Online hot backup while UserStore stays open in WAL mode.
    let backup_dir = dir.path().join("backup-clean");
    let manifest = create_online_backup(&db_path, &blobs, &backup_dir).expect("create backup");
    assert_eq!(manifest.format_version, BACKUP_FORMAT_VERSION_V1);
    assert_eq!(manifest.store_epoch, expected_epoch);
    assert_eq!(manifest.head_seq, expected_head);
    assert_eq!(manifest.blobs.len(), 1);
    assert_eq!(manifest.blobs[0].sha256, blob_meta.sha256);
    assert!(manifest.uncached_remote_blobs.is_empty());

    let report = verify_backup(&backup_dir).expect("verify clean backup");
    assert!(report.ok);
    assert_eq!(report.store_epoch, expected_epoch);
    assert_eq!(report.head_seq, expected_head);
    assert_eq!(report.verified_blobs, 1);
    assert_eq!(report.documents_count, 1);

    // 2. Concurrent live UserStore writes stay unblocked during a second online backup.
    let concurrent_dir = dir.path().join("backup-concurrent");
    std::thread::scope(|scope| {
        let store_ref = &store;
        let writer = scope.spawn(move || {
            for idx in 0..6 {
                store_ref
                    .commit_events(
                        EventActor::User,
                        &[DomainCommand::IngestDocument {
                            id: format!("concurrent-doc-{idx}"),
                            source_id: None,
                            kind: DocumentKind::StreamItem,
                            canonical_url: Some(format!("https://example.com/live/{idx}")),
                            title: format!("Live Write {idx}"),
                            author: None,
                            summary: "Written while backup runs".to_owned(),
                            content_html: "<p>Live write.</p>".to_owned(),
                            plain_text: "Live write.".to_owned(),
                            published_at: BASE_TS + 1_000 + idx,
                            published_at_estimated: None,
                            attachments: None,
                            thread_parent_id: None,
                        }],
                    )
                    .expect("concurrent commit succeeds");
            }
        });
        let backup_manifest = create_online_backup(&db_path, &blobs, &concurrent_dir)
            .expect("concurrent online backup succeeds");
        writer.join().expect("writer thread joined");
        let concurrent_report = verify_backup(&concurrent_dir).expect("verify concurrent backup");
        assert!(concurrent_report.ok);
        assert_eq!(concurrent_report.store_epoch, expected_epoch);
        assert_eq!(concurrent_report.head_seq, backup_manifest.head_seq);
        assert_eq!(concurrent_report.verified_blobs, 1);
    });
    assert!(store.head_seq().expect("head after") >= expected_head + 6);

    // 3. Corrupting 1 byte in backed-up lumi.sqlite fails SHA-256 check BEFORE SQLite open.
    let bad_sqlite_dir = dir.path().join("backup-bad-sqlite");
    copy_dir_recursive(&backup_dir, &bad_sqlite_dir);
    let bad_sqlite_path = bad_sqlite_dir.join("lumi.sqlite");
    let mut sqlite_bytes = fs::read(&bad_sqlite_path).expect("read backup sqlite");
    let mid = sqlite_bytes.len() / 2;
    sqlite_bytes[mid] ^= 0x01;
    fs::write(&bad_sqlite_path, &sqlite_bytes).expect("write corrupted sqlite");
    let sqlite_err = verify_backup(&bad_sqlite_dir).expect_err("corrupted sqlite must fail");
    assert_eq!(sqlite_err.code(), ErrorCode::ValidationFailed);
    assert!(
        sqlite_err.to_string().contains("SHA-256"),
        "expected SHA-256 checksum failure before SQLite open, got: {sqlite_err}"
    );

    // 4. Corrupting 1 byte in backed-up CAS blob fails blob SHA-256 check.
    let bad_blob_dir = dir.path().join("backup-bad-blob");
    copy_dir_recursive(&backup_dir, &bad_blob_dir);
    let bad_blob_path = bad_blob_dir
        .join("blobs")
        .join(&blob_meta.sha256[..2])
        .join(&blob_meta.sha256);
    let mut blob_bytes = fs::read(&bad_blob_path).expect("read backup blob");
    blob_bytes[0] ^= 0x80;
    fs::write(&bad_blob_path, &blob_bytes).expect("write corrupted blob");
    let blob_err = verify_backup(&bad_blob_dir).expect_err("corrupted blob must fail");
    assert_eq!(blob_err.code(), ErrorCode::ValidationFailed);
    assert!(
        blob_err.to_string().contains("SHA-256"),
        "expected blob SHA-256 mismatch, got: {blob_err}"
    );

    // 5. Injecting CREATE TRIGGER (and recomputing sqlite_sha256 & byte_length in manifest)
    //    is still caught by verify_backup's defensive zero-trigger/view check!
    let trigger_dir = dir.path().join("backup-trigger");
    copy_dir_recursive(&backup_dir, &trigger_dir);
    let trigger_sqlite = trigger_dir.join("lumi.sqlite");
    {
        let conn = Connection::open_with_flags(&trigger_sqlite, OpenFlags::SQLITE_OPEN_READ_WRITE)
            .expect("open copied sqlite rw");
        conn.execute(
            "CREATE TRIGGER evil_trigger AFTER INSERT ON documents BEGIN SELECT 1; END;",
            [],
        )
        .expect("inject trigger");
    }
    let (new_sha, new_len) = sha256_file(&trigger_sqlite);
    let trigger_manifest_path = trigger_dir.join("backup-manifest.json");
    let mut trigger_manifest: BackupManifestV1 =
        serde_json::from_slice(&fs::read(&trigger_manifest_path).expect("read manifest"))
            .expect("parse manifest");
    trigger_manifest.sqlite_sha256 = new_sha;
    trigger_manifest.sqlite_byte_length = new_len;
    fs::write(
        &trigger_manifest_path,
        serde_json::to_vec_pretty(&trigger_manifest).expect("serialize manifest"),
    )
    .expect("rewrite manifest");
    let trigger_err = verify_backup(&trigger_dir).expect_err("trigger must be rejected");
    assert_eq!(trigger_err.code(), ErrorCode::ValidationFailed);
    assert!(
        trigger_err.to_string().contains("trigger/view"),
        "expected forbidden trigger/view error, got: {trigger_err}"
    );

    // 6. Path-traversal sha256 ("../../outside") in backup-manifest.json is rejected.
    let traversal_dir = dir.path().join("backup-traversal");
    copy_dir_recursive(&backup_dir, &traversal_dir);
    let trav_manifest_path = traversal_dir.join("backup-manifest.json");
    let mut trav_manifest: BackupManifestV1 =
        serde_json::from_slice(&fs::read(&trav_manifest_path).expect("read manifest"))
            .expect("parse manifest");
    trav_manifest.blobs[0].sha256 = "../../outside".to_owned();
    fs::write(
        &trav_manifest_path,
        serde_json::to_vec_pretty(&trav_manifest).expect("serialize manifest"),
    )
    .expect("rewrite traversal manifest");
    let trav_err = verify_backup(&traversal_dir).expect_err("path traversal digest must fail");
    assert_eq!(trav_err.code(), ErrorCode::ValidationFailed);

    // 7. M5: SQLite WAL/SHM/journal sidecar files inside backup dir are rejected before SQLite open.
    for sidecar in ["lumi.sqlite-wal", "lumi.sqlite-shm", "lumi.sqlite-journal"] {
        let sidecar_dir = dir.path().join(format!("backup-{sidecar}"));
        copy_dir_recursive(&backup_dir, &sidecar_dir);
        fs::write(sidecar_dir.join(sidecar), b"stale-sidecar-bytes")
            .expect("write synthetic sidecar");
        let sidecar_err = verify_backup(&sidecar_dir).expect_err("sidecar must be rejected");
        assert_eq!(
            sidecar_err.code(),
            ErrorCode::ValidationFailed,
            "expected ValidationFailed for sidecar {sidecar}, got: {sidecar_err}"
        );
        assert!(
            sidecar_err.to_string().contains(sidecar),
            "expected sidecar name {sidecar} in error, got: {sidecar_err}"
        );
    }

    // 8. M5 (Unix): symlinked backup root directory and symlinked `blobs/<aa>` shard dir rejected.
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;

        let root_link = dir.path().join("backup-root-symlink");
        symlink(&backup_dir, &root_link).expect("create root dir symlink");
        let root_err =
            verify_backup(&root_link).expect_err("symlinked backup root must be rejected");
        assert_eq!(root_err.code(), ErrorCode::ValidationFailed);

        let shard_link_dir = dir.path().join("backup-shard-symlink");
        copy_dir_recursive(&backup_dir, &shard_link_dir);
        let shard = &blob_meta.sha256[..2];
        let shard_dst = shard_link_dir.join("blobs").join(shard);
        fs::remove_dir_all(&shard_dst).expect("remove copied shard dir");
        symlink(backup_dir.join("blobs").join(shard), &shard_dst)
            .expect("create shard dir symlink");
        let shard_err =
            verify_backup(&shard_link_dir).expect_err("symlinked blob shard must be rejected");
        assert_eq!(shard_err.code(), ErrorCode::ValidationFailed);

        // MED-5: symlinked manifest, sqlite snapshot, and blob files are rejected via O_NOFOLLOW.
        let sqlite_link_dir = dir.path().join("backup-sqlite-symlink");
        copy_dir_recursive(&backup_dir, &sqlite_link_dir);
        fs::remove_file(sqlite_link_dir.join("lumi.sqlite")).expect("remove copied sqlite");
        symlink(
            backup_dir.join("lumi.sqlite"),
            sqlite_link_dir.join("lumi.sqlite"),
        )
        .expect("symlink sqlite file");
        assert_eq!(
            verify_backup(&sqlite_link_dir)
                .expect_err("symlinked lumi.sqlite must be rejected")
                .code(),
            ErrorCode::ValidationFailed
        );

        let manifest_link_dir = dir.path().join("backup-manifest-symlink");
        copy_dir_recursive(&backup_dir, &manifest_link_dir);
        fs::remove_file(manifest_link_dir.join("backup-manifest.json"))
            .expect("remove copied manifest");
        symlink(
            backup_dir.join("backup-manifest.json"),
            manifest_link_dir.join("backup-manifest.json"),
        )
        .expect("symlink manifest file");
        assert_eq!(
            verify_backup(&manifest_link_dir)
                .expect_err("symlinked backup-manifest.json must be rejected")
                .code(),
            ErrorCode::ValidationFailed
        );

        let blob_link_dir = dir.path().join("backup-blob-symlink");
        copy_dir_recursive(&backup_dir, &blob_link_dir);
        let blob_dst = blob_link_dir
            .join("blobs")
            .join(shard)
            .join(&blob_meta.sha256);
        fs::remove_file(&blob_dst).expect("remove copied blob file");
        symlink(
            backup_dir.join("blobs").join(shard).join(&blob_meta.sha256),
            &blob_dst,
        )
        .expect("symlink blob file");
        assert_eq!(
            verify_backup(&blob_link_dir)
                .expect_err("symlinked CAS blob file must be rejected")
                .code(),
            ErrorCode::ValidationFailed
        );
    }

    // 9. MED-5: Injecting CREATE VIEW (with recomputed SHA-256) is also rejected by verify_backup.
    let view_dir = dir.path().join("backup-view");
    copy_dir_recursive(&backup_dir, &view_dir);
    let view_sqlite = view_dir.join("lumi.sqlite");
    {
        let conn = Connection::open_with_flags(&view_sqlite, OpenFlags::SQLITE_OPEN_READ_WRITE)
            .expect("open copied sqlite rw");
        conn.execute("CREATE VIEW evil_view AS SELECT id FROM documents;", [])
            .expect("inject view");
    }
    let (view_sha, view_len) = sha256_file(&view_sqlite);
    let view_manifest_path = view_dir.join("backup-manifest.json");
    let mut view_manifest: BackupManifestV1 =
        serde_json::from_slice(&fs::read(&view_manifest_path).expect("read manifest"))
            .expect("parse manifest");
    view_manifest.sqlite_sha256 = view_sha;
    view_manifest.sqlite_byte_length = view_len;
    fs::write(
        &view_manifest_path,
        serde_json::to_vec_pretty(&view_manifest).expect("serialize manifest"),
    )
    .expect("rewrite view manifest");
    let view_err = verify_backup(&view_dir).expect_err("view must be rejected");
    assert_eq!(view_err.code(), ErrorCode::ValidationFailed);
    assert!(
        view_err.to_string().contains("trigger/view"),
        "expected forbidden trigger/view error, got: {view_err}"
    );
}

#[test]
fn lossless_unknown_event_actor_round_trips_sync_and_e2ee_and_normalizes_invalid_actors() {
    let dir = tempdir().expect("create temp dir");
    let store = UserStore::open_empty(dir.path().join("lumi.sqlite")).expect("open store");

    let valid_unknown_json = json!({
        "seq": 0,
        "event_id": "evt-unknown-fed-1",
        "hlc_ts": BASE_TS + 100,
        "actor": "federation_bridge_v4",
        "command": {
            "op": "ingest_document",
            "id": "inert-fed-doc",
            "source_id": null,
            "kind": "stream_item",
            "canonical_url": "https://fed.example.com/post/1",
            "title": "Should Stay Inert",
            "author": null,
            "summary": "Must never project",
            "content_html": "<p>Inert</p>",
            "plain_text": "Inert",
            "published_at": BASE_TS + 100
        }
    });
    let oversized_actor = "x".repeat(200);
    let oversized_json = json!({
        "seq": 0,
        "event_id": "evt-unknown-long-2",
        "hlc_ts": BASE_TS + 200,
        "actor": oversized_actor,
        "command": {
            "op": "ingest_document",
            "id": "inert-long-doc",
            "source_id": null,
            "kind": "stream_item",
            "canonical_url": "https://fed.example.com/post/2",
            "title": "Oversized Actor Doc",
            "author": null,
            "summary": "Must stay inert",
            "content_html": "<p>Inert</p>",
            "plain_text": "Inert",
            "published_at": BASE_TS + 200
        }
    });
    let ctrl_json = json!({
        "seq": 0,
        "event_id": "evt-unknown-ctrl-3",
        "hlc_ts": BASE_TS + 300,
        "actor": "bad\nactor\u{0007}ctrl",
        "command": {
            "op": "ingest_document",
            "id": "inert-ctrl-doc",
            "source_id": null,
            "kind": "stream_item",
            "canonical_url": "https://fed.example.com/post/3",
            "title": "Control Char Actor Doc",
            "author": null,
            "summary": "Must stay inert",
            "content_html": "<p>Inert</p>",
            "plain_text": "Inert",
            "published_at": BASE_TS + 300
        }
    });

    let ev_fed: DomainEvent =
        serde_json::from_value(valid_unknown_json).expect("deserialize federation_bridge_v4");
    let ev_long: DomainEvent =
        serde_json::from_value(oversized_json).expect("deserialize oversized actor");
    let ev_ctrl: DomainEvent =
        serde_json::from_value(ctrl_json).expect("deserialize control-char actor");
    assert_eq!(
        ev_fed.actor,
        EventActor::Unknown("federation_bridge_v4".to_owned())
    );

    let push_resp = store
        .apply_remote_events(&[ev_fed, ev_long, ev_ctrl])
        .expect("apply remote unknown-actor batch");
    assert_eq!(push_resp.accepted, 3, "batch must accept without failing");
    assert!(push_resp.rejected.is_empty());

    // Verify exact domain_events.actor SQLite storage.
    let stored_actors: Vec<(String, String)> = store
        .with_connection(|conn| {
            let mut stmt =
                conn.prepare("SELECT event_id, actor FROM domain_events ORDER BY seq ASC")?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
        })
        .expect("query stored actors");
    assert_eq!(
        stored_actors,
        vec![
            (
                "evt-unknown-fed-1".to_owned(),
                "federation_bridge_v4".to_owned()
            ),
            ("evt-unknown-long-2".to_owned(), "unknown".to_owned()),
            ("evt-unknown-ctrl-3".to_owned(), "unknown".to_owned()),
        ]
    );

    // 100% inert during live ingest!
    assert!(store
        .get_document("inert-fed-doc")
        .expect("get fed doc")
        .is_none());
    assert!(store
        .get_document("inert-long-doc")
        .expect("get long doc")
        .is_none());
    assert!(store
        .get_document("inert-ctrl-doc")
        .expect("get ctrl doc")
        .is_none());

    // Round-trip through pull_events preserves exact "federation_bridge_v4" and normalized "unknown".
    let pulled = store.pull_events(0, 100).expect("pull_events");
    assert_eq!(pulled.events.len(), 3);
    assert_eq!(
        pulled.events[0].actor,
        EventActor::Unknown("federation_bridge_v4".to_owned())
    );
    assert_eq!(pulled.events[1].actor, EventActor::unknown());
    assert_eq!(pulled.events[2].actor, EventActor::unknown());

    // Round-trip through E2EE LPK1 seal/open preserves exact unknown actor string!
    let vault_id = [0x42u8; VAULT_ID_LEN];
    let k_master = [0x99u8; MASTER_KEY_LEN];
    let peer_id = [0x11u8; PEER_ID_LEN];
    let keys = E2eeVaultKeys::derive(vault_id, &k_master).expect("derive vault keys");
    let peer_hmac = compute_peer_hmac(&keys, &peer_id);
    let payload = E2eePackPayload {
        events: pulled.events.clone(),
        raw_commands: BTreeMap::new(),
    };
    let sealed = seal_lpk1_pack(&keys, &peer_id, 1, 1, &payload).expect("seal LPK1");
    let opened = open_lpk1_pack(
        &keys,
        &vault_id,
        1,
        &peer_hmac,
        &sealed.filename,
        &sealed.bytes,
    )
    .expect("open LPK1");
    assert_eq!(opened.payload.events.len(), 3);
    assert_eq!(
        opened.payload.events[0].actor,
        EventActor::Unknown("federation_bridge_v4".to_owned())
    );
    assert_eq!(opened.payload.events[1].actor, EventActor::unknown());
    assert_eq!(opened.payload.events[2].actor, EventActor::unknown());

    // Apply opened LPK1 events on a second peer and rebuild_projections: stays 100% inert!
    let peer_b = UserStore::open_empty(dir.path().join("peer_b.sqlite")).expect("open peer b");
    let b_push = peer_b
        .apply_remote_events(&opened.payload.events)
        .expect("apply on peer b");
    assert_eq!(b_push.accepted, 3);
    store.rebuild_projections().expect("rebuild primary store");
    peer_b.rebuild_projections().expect("rebuild peer b");
    assert!(store.snapshot().expect("snap primary").documents.is_empty());
    assert!(peer_b.snapshot().expect("snap b").documents.is_empty());
    assert_eq!(
        peer_b.pull_events(0, 100).expect("pull b").events[0].actor,
        EventActor::Unknown("federation_bridge_v4".to_owned())
    );

    // L1: Leading-punctuation valid unknown actors round-trip losslessly and remain inert.
    let l1_dir = tempdir().expect("create l1 temp dir");
    let l1_store = UserStore::open_empty(l1_dir.path().join("l1.sqlite")).expect("open l1 store");
    let leading_punct_actors = ["_agent:v4", ".peer-1", ":bot", "-sync"];
    let l1_events: Vec<DomainEvent> = leading_punct_actors
        .iter()
        .enumerate()
        .map(|(idx, actor)| {
            let ev: DomainEvent = serde_json::from_value(json!({
                "seq": 0,
                "event_id": format!("evt-l1-punct-{idx}"),
                "hlc_ts": BASE_TS + 500 + idx as i64,
                "actor": actor,
                "command": {
                    "op": "ingest_document",
                    "id": format!("inert-l1-doc-{idx}"),
                    "source_id": null,
                    "kind": "stream_item",
                    "canonical_url": format!("https://fed.example.com/l1/{idx}"),
                    "title": format!("Inert L1 {idx}"),
                    "author": null,
                    "summary": "Must stay inert",
                    "content_html": "<p>Inert</p>",
                    "plain_text": "Inert",
                    "published_at": BASE_TS + 500 + idx as i64
                }
            }))
            .expect("deserialize leading-punctuation actor");
            assert_eq!(ev.actor, EventActor::Unknown((*actor).to_owned()));
            ev
        })
        .collect();
    let l1_push = l1_store
        .apply_remote_events(&l1_events)
        .expect("apply leading-punctuation actors");
    assert_eq!(l1_push.accepted, leading_punct_actors.len());
    assert!(l1_push.rejected.is_empty());

    let l1_pulled = l1_store.pull_events(0, 100).expect("pull l1 events");
    let expected_l1: Vec<EventActor> = leading_punct_actors
        .iter()
        .map(|a| EventActor::Unknown((*a).to_owned()))
        .collect();
    let pulled_l1_actors: Vec<EventActor> =
        l1_pulled.events.iter().map(|e| e.actor.clone()).collect();
    assert_eq!(pulled_l1_actors, expected_l1);

    let l1_pack = seal_lpk1_pack(
        &keys,
        &peer_id,
        2,
        1,
        &E2eePackPayload {
            events: l1_pulled.events.clone(),
            raw_commands: BTreeMap::new(),
        },
    )
    .expect("seal l1 LPK1");
    let l1_opened = open_lpk1_pack(
        &keys,
        &vault_id,
        2,
        &peer_hmac,
        &l1_pack.filename,
        &l1_pack.bytes,
    )
    .expect("open l1 LPK1");
    let opened_l1_actors: Vec<EventActor> = l1_opened
        .payload
        .events
        .iter()
        .map(|e| e.actor.clone())
        .collect();
    assert_eq!(opened_l1_actors, expected_l1);
    l1_store.rebuild_projections().expect("rebuild l1 store");
    assert!(l1_store.snapshot().expect("l1 snap").documents.is_empty());
}

fn make_chapter_event(
    event_id: &str,
    hlc_ts: i64,
    doc_id: &str,
    rev_id: &str,
    chapter_index: u32,
    title: &str,
    raw_html: &str,
) -> DomainEvent {
    let sanitized = sanitize_book_chapter_html(raw_html, chapter_index, None, None, None);
    let sha = chapter_content_sha256(&sanitized.plain_text);
    let char_count = u32::try_from(sanitized.plain_text.chars().count()).expect("char_count");
    DomainEvent {
        seq: 0,
        event_id: event_id.to_owned(),
        hlc_ts,
        actor: EventActor::User,
        command: DomainCommand::AttachLibraryChapter {
            document_id: doc_id.to_owned(),
            revision_id: rev_id.to_owned(),
            chapter_index,
            part_index: 0,
            total_parts: 1,
            title: title.to_owned(),
            content_html_part: sanitized.content_html,
            plain_text_part: sanitized.plain_text,
            is_nonlinear: false,
            source_href: Some(format!("ch{chapter_index}.xhtml")),
            chapter_key: Some(format!("ch{chapter_index}.xhtml")),
            expected_chapter_sha256: Some(sha),
            expected_char_count: Some(char_count),
        },
    }
}

fn make_import_event(
    event_id: &str,
    hlc_ts: i64,
    doc_id: &str,
    rev_id: &str,
    total_chapters: u32,
) -> DomainEvent {
    DomainEvent {
        seq: 0,
        event_id: event_id.to_owned(),
        hlc_ts,
        actor: EventActor::User,
        command: DomainCommand::ImportLibraryDocument {
            document_id: doc_id.to_owned(),
            source_id: None,
            format: LibraryFormat::Epub,
            title: format!("Commutative Book {rev_id}"),
            author: None,
            summary: "Revision re-anchoring test.".to_owned(),
            published_at: BASE_TS,
            blob_sha256: None,
            blob_mime: None,
            blob_bytes: None,
            total_chapters,
            linear_chapters: total_chapters,
            toc: Vec::new(),
            language: Some("en".to_owned()),
            isbn: None,
            publisher: None,
            revision_id: rev_id.to_owned(),
        },
    }
}

type AnnAnchorTuple = (u32, u32, u32, u32, Option<String>);

fn read_ann_tuple(store: &UserStore, ann_id: &str) -> AnnAnchorTuple {
    let snap = store.snapshot().expect("snapshot");
    let ann = snap
        .annotations
        .iter()
        .find(|a| a.id == ann_id)
        .expect("annotation exists");
    (
        ann.start_block,
        ann.start_sentence,
        ann.end_block,
        ann.end_sentence,
        ann.revision_id.clone(),
    )
}

#[test]
fn annotation_revision_reanchoring_is_commutative_across_all_six_permutations_and_shrink_rev3() {
    let doc_id = "comm-book";
    let rev1_ch0_html = format!(
        "<p>{DUP_QUOTE}</p>\
         <p>Quiet wind swept the courtyard.</p>\
         <p>Lantern light warmed the stone.</p>\
         <p>{DUP_QUOTE}</p>"
    );
    let rev2_ch0_html = format!(
        "<p>Intro paragraph one before opening.</p>\
         <p>Intro paragraph two before opening.</p>\
         <p>{DUP_QUOTE}</p>\
         <p>Quiet wind swept the courtyard.</p>\
         <p>Lantern light warmed the stone.</p>\
         <p>{DUP_QUOTE}</p>"
    );
    let rev3_ch0_html = "<p>Completely rewritten text with the quote removed.</p>";
    let ch1_html = "<p>Second chapter archive sentence stays here.</p>";

    // Sanity-check deterministic block/sentence counts for Rev1 and Rev2 Ch.0.
    let rev1_san = sanitize_book_chapter_html(&rev1_ch0_html, 0, None, None, None);
    assert_eq!(rev1_san.coordinates.block_offsets.len(), 4);
    assert_eq!(rev1_san.coordinates.sentence_offsets.len(), 4);
    let rev2_san = sanitize_book_chapter_html(&rev2_ch0_html, 0, None, None, None);
    assert_eq!(rev2_san.coordinates.block_offsets.len(), 6);
    assert_eq!(rev2_san.coordinates.sentence_offsets.len(), 6);

    let batch_rev1 = vec![
        make_import_event("evt-rev1-meta", BASE_TS + 1_000, doc_id, "rev-1", 2),
        make_chapter_event(
            "evt-rev1-ch0",
            BASE_TS + 1_001,
            doc_id,
            "rev-1",
            0,
            "Ch 0",
            &rev1_ch0_html,
        ),
        make_chapter_event(
            "evt-rev1-ch1",
            BASE_TS + 1_002,
            doc_id,
            "rev-1",
            1,
            "Ch 1",
            ch1_html,
        ),
    ];
    let batch_ann = vec![
        DomainEvent {
            seq: 0,
            event_id: "evt-ann-dup".to_owned(),
            hlc_ts: BASE_TS + 2_000,
            actor: EventActor::User,
            command: DomainCommand::SaveAnnotation {
                id: "ann-dup".to_owned(),
                document_id: doc_id.to_owned(),
                chapter_index: 0,
                start_block: 3,
                start_sentence: 3,
                end_block: 3,
                end_sentence: 3,
                quote_text: DUP_QUOTE.to_owned(),
                note_text: "Second occurrence in block 3".to_owned(),
                color: "yellow".to_owned(),
                revision_id: Some("rev-1".to_owned()),
            },
        },
        DomainEvent {
            seq: 0,
            event_id: "evt-ann-ch1".to_owned(),
            hlc_ts: BASE_TS + 2_001,
            actor: EventActor::User,
            command: DomainCommand::SaveAnnotation {
                id: "ann-ch1".to_owned(),
                document_id: doc_id.to_owned(),
                chapter_index: 1,
                start_block: 0,
                start_sentence: 0,
                end_block: 0,
                end_sentence: 0,
                quote_text: "Second chapter archive sentence stays here.".to_owned(),
                note_text: "Will lose chapter in rev-3 shrink".to_owned(),
                color: "green".to_owned(),
                revision_id: Some("rev-1".to_owned()),
            },
        },
    ];
    let batch_rev2 = vec![
        make_import_event("evt-rev2-meta", BASE_TS + 3_000, doc_id, "rev-2", 2),
        make_chapter_event(
            "evt-rev2-ch0",
            BASE_TS + 3_001,
            doc_id,
            "rev-2",
            0,
            "Ch 0",
            &rev2_ch0_html,
        ),
        make_chapter_event(
            "evt-rev2-ch1",
            BASE_TS + 3_002,
            doc_id,
            "rev-2",
            1,
            "Ch 1",
            ch1_html,
        ),
    ];
    // Rev3 shrinks total_chapters from 2 -> 1 AND deletes DUP_QUOTE from Ch.0.
    let batch_rev3 = vec![
        make_import_event("evt-rev3-meta", BASE_TS + 4_000, doc_id, "rev-3", 1),
        make_chapter_event(
            "evt-rev3-ch0",
            BASE_TS + 4_001,
            doc_id,
            "rev-3",
            0,
            "Ch 0",
            rev3_ch0_html,
        ),
    ];

    // Baseline check on Rev1 alone: block 3 occurrence is selected over block 0.
    let base_dir = tempdir().expect("temp dir");
    let base_store = UserStore::open_empty(base_dir.path().join("base.sqlite")).expect("open");
    base_store
        .apply_remote_events(&batch_rev1)
        .expect("apply rev1");
    base_store
        .apply_remote_events(&batch_ann)
        .expect("apply ann");
    assert_eq!(
        read_ann_tuple(&base_store, "ann-dup"),
        (3, 3, 3, 3, Some("rev-1".to_owned()))
    );

    // Exhaustive 3! = 6 permutations of (Rev1, SaveAnnotation, Rev2).
    let batches = [&batch_rev1, &batch_ann, &batch_rev2];
    let permutations: [[usize; 3]; 6] = [
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ];

    // Under nearest-to-origin hint (3, 3) on Rev2 (duplicates at block 2 and block 5):
    // |2 - 3| = 1 < |5 - 3| = 2, so every permutation converges identically to block 2 on rev-2.
    let mut reference_dup: Option<AnnAnchorTuple> = None;
    let mut reference_ch1: Option<AnnAnchorTuple> = None;

    for (perm_idx, order) in permutations.iter().enumerate() {
        let dir = tempdir().expect("perm temp dir");
        let store = UserStore::open_empty(dir.path().join("perm.sqlite")).expect("open perm");
        for &slot in order {
            let resp = store
                .apply_remote_events(batches[slot])
                .expect("apply batch");
            assert!(
                resp.rejected.is_empty(),
                "perm {perm_idx:?} rejected events: {:?}",
                resp.rejected
            );
        }
        let dup_live = read_ann_tuple(&store, "ann-dup");
        let ch1_live = read_ann_tuple(&store, "ann-ch1");
        assert_eq!(
            dup_live,
            (2, 2, 2, 2, Some("rev-2".to_owned())),
            "unexpected ann-dup coordinates for permutation {order:?}"
        );
        assert_eq!(
            ch1_live,
            (0, 0, 0, 0, Some("rev-2".to_owned())),
            "unexpected ann-ch1 coordinates for permutation {order:?}"
        );
        if let Some(ref expected) = reference_dup {
            assert_eq!(&dup_live, expected, "permutation {order:?} diverged");
        } else {
            reference_dup = Some(dup_live.clone());
        }
        if let Some(ref expected) = reference_ch1 {
            assert_eq!(&ch1_live, expected, "permutation {order:?} ch1 diverged");
        } else {
            reference_ch1 = Some(ch1_live.clone());
        }

        store.rebuild_projections().expect("rebuild perm store");
        assert_eq!(read_ann_tuple(&store, "ann-dup"), dup_live);
        assert_eq!(read_ann_tuple(&store, "ann-ch1"), ch1_live);

        // Apply Rev3 (deletes DUP_QUOTE in Ch.0 and shrinks total_chapters 2 -> 1).
        store.apply_remote_events(&batch_rev3).expect("apply rev3");
        let expected_origin_dup = (3, 3, 3, 3, Some("rev-1".to_owned()));
        let expected_origin_ch1 = (0, 0, 0, 0, Some("rev-1".to_owned()));
        assert_eq!(
            read_ann_tuple(&store, "ann-dup"),
            expected_origin_dup,
            "deleted quote must revert purely to origin for perm {order:?}"
        );
        assert_eq!(
            read_ann_tuple(&store, "ann-ch1"),
            expected_origin_ch1,
            "shrunk chapter annotation must revert purely to origin for perm {order:?}"
        );
        store.rebuild_projections().expect("rebuild after rev3");
        assert_eq!(read_ann_tuple(&store, "ann-dup"), expected_origin_dup);
        assert_eq!(read_ann_tuple(&store, "ann-ch1"), expected_origin_ch1);
    }

    // Reverse arrival where Rev3 arrives BEFORE Rev2, SaveAnnotation, and Rev1 also converges identically.
    let rev_dir = tempdir().expect("rev3-first dir");
    let rev_store = UserStore::open_empty(rev_dir.path().join("rev3_first.sqlite")).expect("open");
    for batch in [&batch_rev3, &batch_ann, &batch_rev2, &batch_rev1] {
        rev_store
            .apply_remote_events(batch)
            .expect("apply reverse batch");
    }
    assert_eq!(
        read_ann_tuple(&rev_store, "ann-dup"),
        (3, 3, 3, 3, Some("rev-1".to_owned()))
    );
    assert_eq!(
        read_ann_tuple(&rev_store, "ann-ch1"),
        (0, 0, 0, 0, Some("rev-1".to_owned()))
    );
    rev_store.rebuild_projections().expect("rebuild rev3-first");
    assert_eq!(
        read_ann_tuple(&rev_store, "ann-dup"),
        (3, 3, 3, 3, Some("rev-1".to_owned()))
    );
    assert_eq!(
        read_ann_tuple(&rev_store, "ann-ch1"),
        (0, 0, 0, 0, Some("rev-1".to_owned()))
    );

    // Additional wide-separation duplicate check (Block 0 vs Block 6, hint Block 6):
    // prepending 2 intro blocks moves Block 6 -> Block 8 (|8 - 6| = 2 < |2 - 6| = 4).
    let wide_doc = "comm-book-wide";
    let wide_r1 = format!(
        "<p>{DUP_QUOTE}</p><p>B1.</p><p>B2.</p><p>B3.</p><p>B4.</p><p>B5.</p><p>{DUP_QUOTE}</p>"
    );
    let wide_r2 = format!("<p>I0.</p><p>I1.</p>{wide_r1}");
    let w_b1 = vec![
        make_import_event("w-r1-m", BASE_TS + 1_000, wide_doc, "rev-1", 1),
        make_chapter_event(
            "w-r1-c0",
            BASE_TS + 1_001,
            wide_doc,
            "rev-1",
            0,
            "C0",
            &wide_r1,
        ),
    ];
    let w_ba = vec![DomainEvent {
        seq: 0,
        event_id: "w-ann".to_owned(),
        hlc_ts: BASE_TS + 2_000,
        actor: EventActor::User,
        command: DomainCommand::SaveAnnotation {
            id: "w-ann-6".to_owned(),
            document_id: wide_doc.to_owned(),
            chapter_index: 0,
            start_block: 6,
            start_sentence: 6,
            end_block: 6,
            end_sentence: 6,
            quote_text: DUP_QUOTE.to_owned(),
            note_text: "Far second duplicate".to_owned(),
            color: "yellow".to_owned(),
            revision_id: Some("rev-1".to_owned()),
        },
    }];
    let w_b2 = vec![
        make_import_event("w-r2-m", BASE_TS + 3_000, wide_doc, "rev-2", 1),
        make_chapter_event(
            "w-r2-c0",
            BASE_TS + 3_001,
            wide_doc,
            "rev-2",
            0,
            "C0",
            &wide_r2,
        ),
    ];
    let w_batches = [&w_b1, &w_ba, &w_b2];
    for order in permutations {
        let dir = tempdir().expect("wide temp dir");
        let store = UserStore::open_empty(dir.path().join("wide.sqlite")).expect("open wide");
        for slot in order {
            store
                .apply_remote_events(w_batches[slot])
                .expect("apply wide batch");
        }
        let live = read_ann_tuple(&store, "w-ann-6");
        assert_eq!(live, (8, 8, 8, 8, Some("rev-2".to_owned())));
        store.rebuild_projections().expect("rebuild wide");
        assert_eq!(read_ann_tuple(&store, "w-ann-6"), live);
    }

    // M4: Out-of-order SaveAnnotation events sharing the same `id` across DIFFERENT
    // `document_id` and `chapter_index` values MUST converge identically in both arrival orders.
    let seed_docs = vec![
        make_import_event("m4-doc-a", BASE_TS + 100, "m4-book-a", "rev-a1", 2),
        make_chapter_event(
            "m4-a-c0",
            BASE_TS + 101,
            "m4-book-a",
            "rev-a1",
            0,
            "A0",
            "<p>Alpha chapter zero anchor sentence.</p>",
        ),
        make_chapter_event(
            "m4-a-c1",
            BASE_TS + 102,
            "m4-book-a",
            "rev-a1",
            1,
            "A1",
            "<p>Alpha chapter one anchor sentence.</p>",
        ),
        make_import_event("m4-doc-b", BASE_TS + 103, "m4-book-b", "rev-b1", 2),
        make_chapter_event(
            "m4-b-c0",
            BASE_TS + 104,
            "m4-book-b",
            "rev-b1",
            0,
            "B0",
            "<p>Beta chapter zero anchor sentence.</p>",
        ),
        make_chapter_event(
            "m4-b-c1",
            BASE_TS + 105,
            "m4-book-b",
            "rev-b1",
            1,
            "B1",
            "<p>Beta chapter one anchor sentence.</p>",
        ),
    ];

    let e1 = DomainEvent {
        seq: 0,
        event_id: "evt-m4-older".to_owned(),
        hlc_ts: BASE_TS + 2_000,
        actor: EventActor::User,
        command: DomainCommand::SaveAnnotation {
            id: "ann-m4-shared".to_owned(),
            document_id: "m4-book-a".to_owned(),
            chapter_index: 0,
            start_block: 0,
            start_sentence: 0,
            end_block: 0,
            end_sentence: 0,
            quote_text: "Alpha chapter zero anchor sentence.".to_owned(),
            note_text: "Older cross-doc note".to_owned(),
            color: "yellow".to_owned(),
            revision_id: Some("rev-a1".to_owned()),
        },
    };
    let e2 = DomainEvent {
        seq: 0,
        event_id: "evt-m4-newer".to_owned(),
        hlc_ts: BASE_TS + 3_000,
        actor: EventActor::User,
        command: DomainCommand::SaveAnnotation {
            id: "ann-m4-shared".to_owned(),
            document_id: "m4-book-b".to_owned(),
            chapter_index: 1,
            start_block: 0,
            start_sentence: 0,
            end_block: 0,
            end_sentence: 0,
            quote_text: "Beta chapter one anchor sentence.".to_owned(),
            note_text: "Newer cross-doc note".to_owned(),
            color: "blue".to_owned(),
            revision_id: Some("rev-b1".to_owned()),
        },
    };
    let tie1 = DomainEvent {
        seq: 0,
        event_id: "evt-m4-tie-1".to_owned(),
        hlc_ts: BASE_TS + 4_000,
        actor: EventActor::User,
        command: DomainCommand::SaveAnnotation {
            id: "ann-m4-tie".to_owned(),
            document_id: "m4-book-a".to_owned(),
            chapter_index: 1,
            start_block: 0,
            start_sentence: 0,
            end_block: 0,
            end_sentence: 0,
            quote_text: "Alpha chapter one anchor sentence.".to_owned(),
            note_text: "Tie loser".to_owned(),
            color: "green".to_owned(),
            revision_id: Some("rev-a1".to_owned()),
        },
    };
    let tie2 = DomainEvent {
        seq: 0,
        event_id: "evt-m4-tie-2".to_owned(),
        hlc_ts: BASE_TS + 4_000,
        actor: EventActor::User,
        command: DomainCommand::SaveAnnotation {
            id: "ann-m4-tie".to_owned(),
            document_id: "m4-book-b".to_owned(),
            chapter_index: 0,
            start_block: 0,
            start_sentence: 0,
            end_block: 0,
            end_sentence: 0,
            quote_text: "Beta chapter zero anchor sentence.".to_owned(),
            note_text: "Tie winner".to_owned(),
            color: "pink".to_owned(),
            revision_id: Some("rev-b1".to_owned()),
        },
    };

    let m4_dir = tempdir().expect("m4 temp dir");
    let store_ab = UserStore::open_empty(m4_dir.path().join("ab.sqlite")).expect("open ab");
    let store_ba = UserStore::open_empty(m4_dir.path().join("ba.sqlite")).expect("open ba");
    store_ab
        .apply_remote_events(&seed_docs)
        .expect("seed docs ab");
    store_ba
        .apply_remote_events(&seed_docs)
        .expect("seed docs ba");

    store_ab
        .apply_remote_events(&[e1.clone(), e2.clone(), tie1.clone(), tie2.clone()])
        .expect("apply [e1, e2] order");
    store_ba
        .apply_remote_events(&[e2, e1, tie2, tie1])
        .expect("apply [e2, e1] order");

    let snap_ab = serde_json::to_value(store_ab.snapshot().expect("snap ab").annotations)
        .expect("serialize ab annotations");
    let snap_ba = serde_json::to_value(store_ba.snapshot().expect("snap ba").annotations)
        .expect("serialize ba annotations");
    assert_eq!(
        snap_ab, snap_ba,
        "M4 out-of-order SaveAnnotation across document_id/chapter_index must converge identically"
    );

    let ab_shared = store_ab
        .snapshot()
        .expect("snap ab check")
        .annotations
        .into_iter()
        .find(|a| a.id == "ann-m4-shared")
        .expect("ann-m4-shared present");
    assert_eq!(ab_shared.document_id, "m4-book-b");
    assert_eq!(ab_shared.chapter_index, 1);
    assert_eq!(ab_shared.note_text, "Newer cross-doc note");

    let ab_tie = store_ab
        .snapshot()
        .expect("snap ab tie")
        .annotations
        .into_iter()
        .find(|a| a.id == "ann-m4-tie")
        .expect("ann-m4-tie present");
    assert_eq!(ab_tie.document_id, "m4-book-b");
    assert_eq!(ab_tie.chapter_index, 0);
    assert_eq!(ab_tie.note_text, "Tie winner");

    store_ab.rebuild_projections().expect("rebuild ab");
    store_ba.rebuild_projections().expect("rebuild ba");
    assert_eq!(
        serde_json::to_value(store_ab.snapshot().expect("rebuilt ab").annotations).unwrap(),
        snap_ab
    );
    assert_eq!(
        serde_json::to_value(store_ba.snapshot().expect("rebuilt ba").annotations).unwrap(),
        snap_ab
    );
}

#[tokio::test]
async fn capability_broker_blocks_public_ip_ollama_without_egress_grant() {
    let dir = tempdir().expect("create temp dir");
    let store = UserStore::open_empty(dir.path().join("lumi.sqlite")).expect("open store");
    let vault = SecretVault::new(dir.path().join("secrets.json"));
    let ssrf = SsrfGuard::default();
    let ai = AiProviderService::new(ssrf.clone());

    let doc_id = "ollama-egress-doc";
    store
        .commit_events(
            EventActor::User,
            &[
                DomainCommand::IngestDocument {
                    id: doc_id.to_owned(),
                    source_id: None,
                    kind: DocumentKind::StreamItem,
                    canonical_url: Some("https://example.com/private-note".to_owned()),
                    title: "Private Note".to_owned(),
                    author: None,
                    summary: "Summary text.".to_owned(),
                    content_html:
                        "<p>Sensitive reading body that must not egress without grant.</p>"
                            .to_owned(),
                    plain_text: "Sensitive reading body that must not egress without grant."
                        .to_owned(),
                    published_at: BASE_TS,
                    published_at_estimated: None,
                    attachments: None,
                    thread_parent_id: None,
                },
                DomainCommand::SetDocumentState {
                    document_id: doc_id.to_owned(),
                    is_read: None,
                    is_starred: None,
                    read_later: None,
                    progress_observed_at: Some(BASE_TS + 100),
                    cursor: Some(ReadingCursor {
                        chapter_index: 0,
                        block_index: 0,
                        sentence_index: 0,
                        scroll_ratio: 1.0,
                        media_position_ms: None,
                        revision_id: None,
                    }),
                    rule_id: None,
                },
            ],
        )
        .expect("seed doc");

    let view = FencedStoreView::new(&store);
    let provider_id = "public-ip-ollama";
    view.upsert_ai_provider(
        &vault,
        true,
        &UpsertAiProviderRequest {
            id: Some(provider_id.to_owned()),
            name: "Public Ollama".to_owned(),
            kind: AiProviderKind::Ollama,
            endpoint_url: Some("http://93.184.216.34:11434/api/chat".to_owned()),
            model: Some("llama3".to_owned()),
            api_key: None,
            allow_private_endpoint: true,
            enabled: true,
            max_context_chars: Some(8192),
        },
    )
    .expect("register public-IP Ollama provider");

    let llm_cap = Capability::LlmInvoke {
        provider_ids: vec![provider_id.to_owned()],
        max_tokens_per_call: 256,
        max_calls_per_day: 10,
    };
    let read_cap = Capability::ReadFencedContext { max_spans: 2 };
    let manifest = PluginManifestV1 {
        schema_version: PLUGIN_SCHEMA_VERSION,
        id: "ollama_probe".to_owned(),
        name: "Ollama Probe".to_owned(),
        version: "1.0.0".to_owned(),
        runtime: PluginRuntime::Declarative,
        domains: vec![PluginDomain::Reader],
        capabilities: vec![
            CapabilityRequest {
                capability: llm_cap.clone(),
                rationale: "Invoke configured Ollama provider".to_owned(),
            },
            CapabilityRequest {
                capability: read_cap.clone(),
                rationale: "Read visible spans".to_owned(),
            },
        ],
        contributions: Vec::new(),
        services: Vec::new(),
        entry_sha256: None,
        min_core_version: 1,
    };
    install_plugin(
        &view,
        &ssrf,
        &InstallPluginRequest {
            manifest,
            package: None,
            allow_unsigned_dev: Some(true),
            allow_downgrade: None,
            allow_publisher_change: None,
        },
    )
    .expect("install declarative plugin");
    let record = grant_plugin_capabilities(
        &view,
        "ollama_probe",
        &GrantPluginCapabilitiesRequest {
            capabilities: vec![llm_cap.clone(), read_cap],
            enabled: true,
            expires_in_days: None,
        },
    )
    .expect("enable plugin with llm_invoke grant");

    // Zero ai_egress_grants configured -> public-IP Ollama MUST be rejected even with
    // allow_private_endpoint = true and caller_allows_private = true!
    let broker = CapabilityBroker::new(&view, &record).expect("construct broker");
    let err = broker
        .invoke_llm(
            &vault,
            &ai,
            true,
            &[provider_id.to_owned()],
            256,
            10,
            Some(doc_id),
            None,
        )
        .await
        .expect_err("public-IP Ollama without egress grant must fail");
    assert_eq!(err.code(), ErrorCode::Forbidden);

    let audit = view
        .list_plugin_audit(Some("ollama_probe"), 20)
        .expect("list plugin audit");
    assert!(
        audit.iter().any(|entry| {
            entry.capability == "llm_invoke"
                && entry.decision == PluginAuditDecision::Deny
                && entry.reason == "egress_grant_required"
        }),
        "expected deny audit row with reason='egress_grant_required', got: {audit:?}"
    );

    // Same check via top-level `evaluate_plugin` entry point.
    let eval_err = evaluate_plugin(
        &view,
        &vault,
        &ssrf,
        &ai,
        true,
        "ollama_probe",
        &EvaluatePluginRequest {
            document_id: Some(doc_id.to_owned()),
            invoke_capability: Some(llm_cap),
            ..EvaluatePluginRequest::default()
        },
    )
    .await
    .expect_err("evaluate_plugin must also block ungranted public-IP Ollama");
    assert_eq!(eval_err.code(), ErrorCode::Forbidden);
}
