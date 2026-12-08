//! Adversarial red-team cryptography and lock-free distributed sync tests for
//! Milestone M3 E2EE v3 (Gate 1 findings C2, C3, H4, H5, H12, M1, M2, M3, M4, M12).

use std::collections::BTreeMap;
use std::io::{Cursor, Write};
use std::sync::Arc;

use base64::{engine::general_purpose::STANDARD, Engine as _};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use flate2::write::DeflateEncoder;
use flate2::Compression;
use hkdf::Hkdf;
use lumi_core::blobs::CasBlobStore;
use lumi_core::e2ee::{
    self, E2eePackPayload, E2eeSyncCoordinator, E2eeVaultKeys, PeerHeadManifest,
    ValidatedVaultManifest, VaultManifestV3,
};
use lumi_core::error::{ErrorCode, LumiError, LumiResult};
use lumi_core::library::import_library_file;
use lumi_core::models::{
    ConfigureE2eeRequest, DocumentKind, DomainCommand, DomainEvent, E2eeBackendKind,
    E2eeStatusSnapshot, E2eeSyncReport, EventActor, ImportLibraryFileRequest, LibraryDocumentMeta,
    LibraryFormat, ReviewVocabCardRequest, RotateE2eePassphraseRequest, UnlockE2eeRequest,
    VocabCardState, VocabReviewRating,
};
use lumi_core::net::SsrfGuard;
use lumi_core::object_store::{
    BoxFuture, MemoryObjectStore, ObjectStoreBackend, RemoteObjectEntry,
};
use lumi_core::secrets::SecretVault;
use lumi_core::vocab::{
    build_upsert_vocab_command, commit_vocab_review, deterministic_vocab_card_id, get_vocab_stats,
    list_vocab_cards, UpsertVocabCardInput,
};
use lumi_core::UserStore;
use parking_lot::Mutex;
use rusqlite::params;
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

const PASS_V1: &str = "aurora-cedar-cipher-v1";
const PASS_V2: &str = "zephyr-granite-cipher-v2";
const PASS_V3: &str = "obsidian-quartz-cipher-v3";

// ==================== Shared Crypto & Fixture Helpers ====================

fn test_vault_keys() -> (
    [u8; e2ee::VAULT_ID_LEN],
    [u8; e2ee::MASTER_KEY_LEN],
    E2eeVaultKeys,
) {
    let vault_id = [0x17u8; e2ee::VAULT_ID_LEN];
    let k_master = [0x5Au8; e2ee::MASTER_KEY_LEN];
    let keys = E2eeVaultKeys::derive(vault_id, &k_master).expect("derive vault keys");
    (vault_id, k_master, keys)
}

fn read_be_u32(slice: &[u8]) -> u32 {
    let arr: [u8; 4] = slice.try_into().expect("4-byte big-endian u32");
    u32::from_be_bytes(arr)
}

fn decode_hex_array<const N: usize>(raw: &str) -> [u8; N] {
    let mut out = [0u8; N];
    hex::decode_to_slice(raw, &mut out).expect("valid fixed-size hex string");
    out
}

fn flip_b64_byte(encoded: &str, index: usize) -> String {
    let mut raw = STANDARD.decode(encoded).expect("valid base64");
    raw[index] ^= 0x01;
    STANDARD.encode(raw)
}

fn flip_first_hex_nibble(raw: &str) -> String {
    let mut chars: Vec<char> = raw.chars().collect();
    chars[0] = if chars[0] == '0' { '1' } else { '0' };
    chars.into_iter().collect()
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|w| w == needle)
}

fn pseudo_random_bytes(byte_count: usize, seed: u64) -> Vec<u8> {
    let mut x = seed.max(1);
    let mut out = Vec::with_capacity(byte_count);
    while out.len() < byte_count {
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        let val = x.wrapping_mul(0x2545_F491_4F6C_DD1D);
        out.extend_from_slice(&val.to_le_bytes());
    }
    out.truncate(byte_count);
    out
}

fn sample_ingest_command(id: &str, title: &str, body: &str) -> DomainCommand {
    DomainCommand::IngestDocument {
        id: id.to_owned(),
        source_id: None,
        kind: DocumentKind::StreamItem,
        canonical_url: Some(format!("https://example.org/docs/{id}")),
        title: title.to_owned(),
        author: Some("Red Team".to_owned()),
        summary: format!("Summary for {id}"),
        content_html: format!("<p>{body}</p>"),
        plain_text: body.to_owned(),
        published_at: 1_740_000_000_000,
        published_at_estimated: None,
        attachments: None,
        thread_parent_id: None,
    }
}

fn sample_event(seq: i64, event_id: &str, doc_id: &str, body: &str) -> DomainEvent {
    DomainEvent {
        seq,
        event_id: event_id.to_owned(),
        hlc_ts: 1_740_000_000_000 + seq,
        actor: EventActor::User,
        command: sample_ingest_command(doc_id, &format!("Title {doc_id}"), body),
    }
}

fn multi_chunk_pack_payload() -> E2eePackPayload {
    // 110 KiB of xorshift64* bytes hex-encoded yields 220 KiB incompressible text across
    // `content_html` and `plain_text`, keeping deflate output well above 192 KiB (>= 3 chunks).
    let body = hex::encode(pseudo_random_bytes(110_000, 0xD1CE_F00D_1234_5678));
    let ev = sample_event(1, "ev-multichunk-1", "doc-multichunk-1", &body);
    let mut raw_commands = BTreeMap::new();
    raw_commands.insert(
        ev.event_id.clone(),
        serde_json::to_string(&ev.command).expect("serialize command"),
    );
    E2eePackPayload {
        events: vec![ev],
        raw_commands,
    }
}

fn split_lpk1_chunk_frames(sealed: &[u8]) -> Vec<Vec<u8>> {
    let header = e2ee::parse_lpk1_header(sealed).expect("valid LPK1 header");
    let mut offset = e2ee::LPK1_HEADER_LEN;
    let mut frames = Vec::with_capacity(header.total_chunks as usize);
    for _ in 0..header.total_chunks {
        let len = read_be_u32(&sealed[offset..offset + 4]) as usize;
        let end = offset + 4 + len;
        frames.push(sealed[offset..end].to_vec());
        offset = end;
    }
    assert_eq!(offset, sealed.len());
    frames
}

fn split_lblob1_frames(encrypted: &[u8]) -> Vec<Vec<u8>> {
    let header = e2ee::parse_lblob1_header(encrypted).expect("valid LBLOB1 header");
    let mut offset = e2ee::LBLOB1_HEADER_LEN;
    let mut frames = Vec::with_capacity(header.total_frames as usize);
    for _ in 0..header.total_frames {
        let len = read_be_u32(&encrypted[offset..offset + 4]) as usize;
        let end = offset + 4 + len;
        frames.push(encrypted[offset..end].to_vec());
        offset = end;
    }
    assert_eq!(offset, encrypted.len());
    frames
}

fn seal_manual_single_chunk_lpk1(
    vault_id: &[u8; e2ee::VAULT_ID_LEN],
    k_master: &[u8; e2ee::MASTER_KEY_LEN],
    peer_id: &[u8; e2ee::PEER_ID_LEN],
    pack_id: &[u8; e2ee::PACK_ID_LEN],
    pack_seq: u64,
    wrap_generation: u32,
    raw_plaintext: &[u8],
) -> Vec<u8> {
    let hk = Hkdf::<Sha256>::new(Some(vault_id), k_master);
    let mut k_pack = [0u8; 32];
    hk.expand(b"lumi:e2ee:v3:pack-aead", &mut k_pack)
        .expect("expand k_pack_aead");

    let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(raw_plaintext).expect("deflate write");
    let compressed = encoder.finish().expect("deflate finish");
    assert!(
        compressed.len() <= e2ee::LPK1_CHUNK_PLAINTEXT_LEN,
        "manual single-chunk payload must compress into one 64 KiB chunk"
    );

    let mut header = [0u8; e2ee::LPK1_HEADER_LEN];
    header[0..4].copy_from_slice(&e2ee::LPK1_MAGIC);
    header[4] = e2ee::LPK1_FLAG_DEFLATE;
    header[8..24].copy_from_slice(vault_id);
    header[24..40].copy_from_slice(peer_id);
    header[40..56].copy_from_slice(pack_id);
    header[56..64].copy_from_slice(&pack_seq.to_be_bytes());
    header[64..68].copy_from_slice(&wrap_generation.to_be_bytes());
    header[68..72].copy_from_slice(&1u32.to_be_bytes());

    let mut nonce = [0u8; e2ee::XNONCE_LEN];
    nonce[0..16].copy_from_slice(pack_id);
    nonce[16..24].copy_from_slice(&0u64.to_be_bytes());

    let mut aad = [0u8; e2ee::LPK1_AAD_LEN];
    aad[0..8].copy_from_slice(e2ee::LPK1_AAD_PREFIX);
    aad[8..24].copy_from_slice(vault_id);
    aad[24..40].copy_from_slice(peer_id);
    aad[40..56].copy_from_slice(pack_id);
    aad[56..64].copy_from_slice(&pack_seq.to_be_bytes());
    aad[64..68].copy_from_slice(&wrap_generation.to_be_bytes());
    aad[68..72].copy_from_slice(&1u32.to_be_bytes());
    aad[72..76].copy_from_slice(&0u32.to_be_bytes());
    aad[76] = 1;
    aad[77] = e2ee::LPK1_FLAG_DEFLATE;

    let cipher = XChaCha20Poly1305::new_from_slice(&k_pack).expect("init cipher");
    let ct = cipher
        .encrypt(
            XNonce::from_slice(&nonce),
            Payload {
                msg: &compressed,
                aad: &aad,
            },
        )
        .expect("encrypt manual chunk");

    let mut out = Vec::with_capacity(e2ee::LPK1_HEADER_LEN + 4 + ct.len());
    out.extend_from_slice(&header);
    out.extend_from_slice(&(ct.len() as u32).to_be_bytes());
    out.extend_from_slice(&ct);
    out
}

fn build_multi_chapter_epub() -> Vec<u8> {
    let container = br#"<?xml version="1.0" encoding="UTF-8"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>"#;

    let opf = br#"<?xml version="1.0" encoding="UTF-8"?>
<package xmlns="http://www.idpf.org/2007/opf" unique-identifier="bookid" version="2.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:opf="http://www.idpf.org/2007/opf">
    <dc:title>Ciphercraft Odyssey SentinelTitle99</dc:title>
    <dc:creator>Ada Lovelace</dc:creator>
    <dc:language>en</dc:language>
    <dc:publisher>Lumi Press</dc:publisher>
    <dc:description>Authenticated sync monograph&mdash;edition one.</dc:description>
    <dc:identifier id="bookid" opf:scheme="ISBN">978-0-13-110362-7</dc:identifier>
  </metadata>
  <manifest>
    <item id="ncx" href="toc.ncx" media-type="application/x-dtbncx+xml"/>
    <item id="fn" href="notes.xhtml" media-type="application/xhtml+xml"/>
    <item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>
    <item id="ch2" href="ch2.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
  <spine toc="ncx">
    <itemref idref="fn" linear="no"/>
    <itemref idref="ch1"/>
    <itemref idref="ch2" linear="yes"/>
  </spine>
</package>"#;

    let ncx = br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE ncx PUBLIC "-//NISO//DTD ncx 2005-1//EN" "http://www.daisy.org/z3986/2005/ncx-2005-1.dtd">
<ncx xmlns="http://www.daisy.org/z3986/2005/ncx/" version="2005-1">
  <navMap>
    <navPoint id="np1" playOrder="1">
      <navLabel><text>Chapter One: Origins</text></navLabel>
      <content src="ch1.xhtml"/>
    </navPoint>
    <navPoint id="np2" playOrder="2">
      <navLabel><text>Chapter Two: Practice</text></navLabel>
      <content src="ch2.xhtml"/>
    </navPoint>
  </navMap>
</ncx>"#;

    let ch1 = br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE html PUBLIC "-//W3C//DTD XHTML 1.1//EN" "http://www.w3.org/TR/xhtml11/DTD/xhtml11.dtd">
<html xmlns="http://www.w3.org/1999/xhtml">
  <head><title>Chapter One</title></head>
  <body>
    <h1 id="ch1_top">Chapter One: Origins</h1>
    <p>SentinelCh1BodyAlpha explores authenticated framing.</p>
    <p>See <a href="notes.xhtml#fn1">note 1</a>.</p>
  </body>
</html>"#;

    let ch2 = br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE html PUBLIC "-//W3C//DTD XHTML 1.1//EN" "http://www.w3.org/TR/xhtml11/DTD/xhtml11.dtd">
<html xmlns="http://www.w3.org/1999/xhtml">
  <head><title>Chapter Two</title></head>
  <body>
    <h1 id="ch2_top">Chapter Two: Practice</h1>
    <p>SentinelCh2BodyBeta explains opaque content addressing and deterministic replay.</p>
  </body>
</html>"#;

    let notes = br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE html PUBLIC "-//W3C//DTD XHTML 1.1//EN" "http://www.w3.org/TR/xhtml11/DTD/xhtml11.dtd">
<html xmlns="http://www.w3.org/1999/xhtml">
  <head><title>Footnotes</title></head>
  <body>
    <aside id="fn1"><p>SentinelFootnoteGamma records proof details.</p></aside>
  </body>
</html>"#;

    let entries: [(&str, &[u8], CompressionMethod); 7] = [
        (
            "mimetype",
            b"application/epub+zip",
            CompressionMethod::Stored,
        ),
        (
            "META-INF/container.xml",
            container,
            CompressionMethod::Deflated,
        ),
        ("OEBPS/content.opf", opf, CompressionMethod::Deflated),
        ("OEBPS/toc.ncx", ncx, CompressionMethod::Deflated),
        ("OEBPS/ch1.xhtml", ch1, CompressionMethod::Deflated),
        ("OEBPS/ch2.xhtml", ch2, CompressionMethod::Deflated),
        ("OEBPS/notes.xhtml", notes, CompressionMethod::Deflated),
    ];

    let mut cursor = Cursor::new(Vec::new());
    {
        let mut writer = ZipWriter::new(&mut cursor);
        for (name, data, method) in entries {
            let opts = SimpleFileOptions::default().compression_method(method);
            writer.start_file(name, opts).expect("start zip entry");
            writer.write_all(data).expect("write zip entry");
        }
        writer.finish().expect("finish zip");
    }
    cursor.into_inner()
}

// ==================== Fault-Injecting & Recording Object Store ====================

#[derive(Default)]
struct FaultState {
    fail_next_lpk_puts: usize,
    write_before_fail: bool,
    put_if_absent_log: Vec<(String, Vec<u8>)>,
}

enum FaultAction {
    FailBeforeWrite,
    WriteThenFail,
    PassThrough,
}

struct FaultInjectingStore {
    inner: Arc<MemoryObjectStore>,
    state: Mutex<FaultState>,
}

impl FaultInjectingStore {
    fn new(inner: Arc<MemoryObjectStore>) -> Self {
        Self {
            inner,
            state: Mutex::new(FaultState::default()),
        }
    }

    fn fail_next_lpk_before_write(&self, count: usize) {
        let mut state = self.state.lock();
        state.fail_next_lpk_puts = count;
        state.write_before_fail = false;
    }

    fn fail_next_lpk_after_write(&self, count: usize) {
        let mut state = self.state.lock();
        state.fail_next_lpk_puts = count;
        state.write_before_fail = true;
    }

    fn clear_faults(&self) {
        let mut state = self.state.lock();
        state.fail_next_lpk_puts = 0;
        state.write_before_fail = false;
    }

    fn lpk_put_attempts(&self) -> Vec<(String, Vec<u8>)> {
        self.state
            .lock()
            .put_if_absent_log
            .iter()
            .filter(|(k, _)| k.ends_with(".lpk"))
            .cloned()
            .collect()
    }

    fn count_put_if_absent_for_key(&self, target_key: &str) -> usize {
        self.state
            .lock()
            .put_if_absent_log
            .iter()
            .filter(|(k, _)| k == target_key)
            .count()
    }
}

impl ObjectStoreBackend for FaultInjectingStore {
    fn kind(&self) -> E2eeBackendKind {
        E2eeBackendKind::Memory
    }

    fn get_object<'a>(&'a self, key: &'a str) -> BoxFuture<'a, LumiResult<Option<Vec<u8>>>> {
        self.inner.get_object(key)
    }

    fn put_object<'a>(
        &'a self,
        key: &'a str,
        bytes: Vec<u8>,
        content_type: &'a str,
    ) -> BoxFuture<'a, LumiResult<()>> {
        self.inner.put_object(key, bytes, content_type)
    }

    fn put_object_if_absent<'a>(
        &'a self,
        key: &'a str,
        bytes: Vec<u8>,
        content_type: &'a str,
    ) -> BoxFuture<'a, LumiResult<bool>> {
        Box::pin(async move {
            let action = {
                let mut state = self.state.lock();
                state
                    .put_if_absent_log
                    .push((key.to_owned(), bytes.clone()));
                if key.ends_with(".lpk") && state.fail_next_lpk_puts > 0 {
                    state.fail_next_lpk_puts -= 1;
                    if state.write_before_fail {
                        FaultAction::WriteThenFail
                    } else {
                        FaultAction::FailBeforeWrite
                    }
                } else {
                    FaultAction::PassThrough
                }
            };
            match action {
                FaultAction::FailBeforeWrite => Err(LumiError::retryable(
                    ErrorCode::FetchFailed,
                    "Injected transient LPK1 upload failure before remote write",
                )),
                FaultAction::WriteThenFail => {
                    let _ = self
                        .inner
                        .put_object_if_absent(key, bytes, content_type)
                        .await?;
                    Err(LumiError::retryable(
                        ErrorCode::FetchFailed,
                        "Injected transient timeout after remote write succeeded",
                    ))
                }
                FaultAction::PassThrough => {
                    self.inner
                        .put_object_if_absent(key, bytes, content_type)
                        .await
                }
            }
        })
    }

    fn head_object<'a>(
        &'a self,
        key: &'a str,
    ) -> BoxFuture<'a, LumiResult<Option<RemoteObjectEntry>>> {
        self.inner.head_object(key)
    }

    fn list_prefix<'a>(
        &'a self,
        prefix: &'a str,
    ) -> BoxFuture<'a, LumiResult<Vec<RemoteObjectEntry>>> {
        self.inner.list_prefix(prefix)
    }
}

// ==================== Multi-Device Harness & Convergence Assertions ====================

struct TestDevice {
    _dir: TempDir,
    store: Arc<UserStore>,
    cas: Arc<CasBlobStore>,
    vault: Arc<SecretVault>,
    coord: E2eeSyncCoordinator,
}

impl TestDevice {
    fn new(name: &str, backend: Arc<dyn ObjectStoreBackend>) -> Self {
        let dir = TempDir::new().expect("create temp dir");
        let root = dir.path().join(name);
        std::fs::create_dir_all(&root).expect("create device root");
        let store = Arc::new(
            UserStore::open_empty(root.join("lumi.sqlite")).expect("open empty user store"),
        );
        let cas = Arc::new(CasBlobStore::new(root.join("blobs")).expect("create CAS blob store"));
        let vault = Arc::new(SecretVault::new(root.join("secrets.json")));
        let coord = E2eeSyncCoordinator::with_backend_override(SsrfGuard::default(), backend);
        Self {
            _dir: dir,
            store,
            cas,
            vault,
            coord,
        }
    }

    async fn configure(&self, namespace: &str, passphrase: &str) -> LumiResult<E2eeStatusSnapshot> {
        let req = ConfigureE2eeRequest {
            enabled: true,
            backend: E2eeBackendKind::Memory,
            endpoint_url: "memory-adversarial".to_owned(),
            bucket_or_root: namespace.to_owned(),
            region: None,
            access_key_or_user: None,
            secret_key_or_password: None,
            passphrase: Some(passphrase.to_owned()),
            allow_private_endpoint: false,
        };
        self.coord
            .configure(
                Arc::clone(&self.store),
                Arc::clone(&self.vault),
                req,
                false,
                None,
            )
            .await
    }

    async fn unlock(&self, passphrase: &str) -> LumiResult<E2eeStatusSnapshot> {
        self.coord
            .unlock(
                Arc::clone(&self.store),
                Arc::clone(&self.vault),
                UnlockE2eeRequest {
                    passphrase: passphrase.to_owned(),
                },
            )
            .await
    }

    async fn rotate(&self, old_pass: &str, new_pass: &str) -> LumiResult<E2eeStatusSnapshot> {
        self.coord
            .rotate_passphrase(
                Arc::clone(&self.store),
                Arc::clone(&self.vault),
                RotateE2eePassphraseRequest {
                    old_passphrase: old_pass.to_owned(),
                    new_passphrase: new_pass.to_owned(),
                },
                None,
            )
            .await
    }

    async fn sync_now(&self) -> LumiResult<E2eeSyncReport> {
        self.coord
            .sync_now(
                Arc::clone(&self.store),
                Arc::clone(&self.cas),
                Arc::clone(&self.vault),
            )
            .await
    }

    fn status(&self) -> E2eeStatusSnapshot {
        self.coord
            .status(&self.store, &self.vault)
            .expect("read e2ee status")
    }

    fn cached_vault_keys(&self) -> ([u8; e2ee::VAULT_ID_LEN], E2eeVaultKeys) {
        let status = self.status();
        let vid_hex = status.vault_id.expect("initialized vault_id");
        let vault_id = decode_hex_array::<{ e2ee::VAULT_ID_LEN }>(&vid_hex);
        let key_hex = self
            .vault
            .get(&e2ee::master_key_vault_entry_name(&vid_hex))
            .expect("read SecretVault")
            .expect("cached master key present");
        let k_master = decode_hex_array::<{ e2ee::MASTER_KEY_LEN }>(key_hex.trim());
        let keys = E2eeVaultKeys::derive(vault_id, &k_master).expect("derive vault keys");
        (vault_id, keys)
    }
}

#[derive(Debug, PartialEq, Eq)]
struct NormalizedDoc {
    id: String,
    source_id: Option<String>,
    kind: DocumentKind,
    title: String,
    author: Option<String>,
    summary: String,
    published_at: i64,
    created_at: i64,
    library_meta: Option<LibraryDocumentMeta>,
}

#[derive(Debug, PartialEq, Eq)]
struct NormalizedAnnotation {
    id: String,
    document_id: String,
    chapter_index: u32,
    start_block: u32,
    start_sentence: u32,
    end_block: u32,
    end_sentence: u32,
    quote_text: String,
    note_text: String,
    color: String,
}

fn normalized_docs(store: &UserStore) -> Vec<NormalizedDoc> {
    let snap = store.snapshot().expect("workspace snapshot");
    let mut docs: Vec<NormalizedDoc> = snap
        .documents
        .into_iter()
        .map(|d| NormalizedDoc {
            id: d.id,
            source_id: d.source_id,
            kind: d.kind,
            title: d.title,
            author: d.author,
            summary: d.summary,
            published_at: d.published_at,
            created_at: d.created_at,
            library_meta: d.library_meta,
        })
        .collect();
    docs.sort_by(|a, b| a.id.cmp(&b.id));
    docs
}

fn normalized_annotations(store: &UserStore) -> Vec<NormalizedAnnotation> {
    let snap = store.snapshot().expect("workspace snapshot");
    let mut anns: Vec<NormalizedAnnotation> = snap
        .annotations
        .into_iter()
        .map(|a| NormalizedAnnotation {
            id: a.id,
            document_id: a.document_id,
            chapter_index: a.chapter_index,
            start_block: a.start_block,
            start_sentence: a.start_sentence,
            end_block: a.end_block,
            end_sentence: a.end_sentence,
            quote_text: a.quote_text,
            note_text: a.note_text,
            color: a.color,
        })
        .collect();
    anns.sort_by(|a, b| a.id.cmp(&b.id));
    anns
}

fn assert_devices_converged(left: &TestDevice, right: &TestDevice) {
    let docs_l = normalized_docs(&left.store);
    let docs_r = normalized_docs(&right.store);
    assert_eq!(docs_l, docs_r, "documents and library metadata diverged");

    for doc in &docs_l {
        let sum_l = left
            .store
            .list_document_chapter_summaries(&doc.id)
            .expect("list left chapter summaries");
        let sum_r = right
            .store
            .list_document_chapter_summaries(&doc.id)
            .expect("list right chapter summaries");
        assert_eq!(
            sum_l, sum_r,
            "chapter summaries diverged for document {}",
            doc.id
        );
        for summary in &sum_l {
            let ch_l = left
                .store
                .get_document_chapter(&doc.id, summary.chapter_index)
                .expect("read left chapter");
            let ch_r = right
                .store
                .get_document_chapter(&doc.id, summary.chapter_index)
                .expect("read right chapter");
            assert_eq!(
                ch_l, ch_r,
                "chapter {} diverged for document {}",
                summary.chapter_index, doc.id
            );
        }
    }

    assert_eq!(
        normalized_annotations(&left.store),
        normalized_annotations(&right.store),
        "annotations diverged"
    );

    let cards_l = list_vocab_cards(&left.store, None).expect("list left vocab cards");
    let cards_r = list_vocab_cards(&right.store, None).expect("list right vocab cards");
    assert_eq!(cards_l, cards_r, "FSRS vocabulary cards diverged");

    let stats_l = get_vocab_stats(&left.store, 1_750_000_000_000).expect("left vocab stats");
    let stats_r = get_vocab_stats(&right.store, 1_750_000_000_000).expect("right vocab stats");
    assert_eq!(stats_l.total_cards, stats_r.total_cards);
    assert_eq!(stats_l.due_now, stats_r.due_now);
    assert_eq!(stats_l.new_count, stats_r.new_count);
    assert_eq!(stats_l.learning_count, stats_r.learning_count);
    assert_eq!(stats_l.review_count, stats_r.review_count);
    assert_eq!(stats_l.relearning_count, stats_r.relearning_count);
    assert_eq!(stats_l.total_reviews, stats_r.total_reviews);
}

async fn assert_remote_store_zero_knowledge(
    store: &MemoryObjectStore,
    forbidden_utf8: &[&str],
    forbidden_raw: &[&[u8]],
) {
    let entries = store
        .list_prefix("")
        .await
        .expect("list all remote objects");
    assert!(
        !entries.is_empty(),
        "remote store should contain E2EE objects"
    );
    for entry in entries {
        let key_lower = entry.key.to_ascii_lowercase();
        for needle in forbidden_utf8 {
            assert!(
                !key_lower.contains(&needle.to_ascii_lowercase()),
                "plaintext marker '{needle}' leaked in remote object key '{}'",
                entry.key
            );
        }
        let bytes = store
            .get_object(&entry.key)
            .await
            .expect("read remote object")
            .expect("listed remote object should exist");
        let bytes_lower: Vec<u8> = bytes.iter().map(u8::to_ascii_lowercase).collect();
        for needle in forbidden_utf8 {
            let needle_lower: Vec<u8> = needle.bytes().map(|b| b.to_ascii_lowercase()).collect();
            assert!(
                !contains_subslice(&bytes_lower, &needle_lower),
                "plaintext marker '{needle}' leaked inside remote object '{}'",
                entry.key
            );
        }
        for raw in forbidden_raw {
            assert!(
                !contains_subslice(&bytes, raw),
                "raw sensitive byte sequence leaked inside remote object '{}'",
                entry.key
            );
        }
    }
}

// ==================== 1. VaultManifestV3 Downgrade & AAD Tamper ====================

#[test]
fn vault_manifest_v3_rejects_argon2id_downgrades_and_malformed_fields_pre_kdf() {
    let base = VaultManifestV3 {
        version: e2ee::VAULT_MANIFEST_VERSION,
        kdf: e2ee::VAULT_KDF_NAME.to_owned(),
        m_kib: e2ee::ARGON2_M_KIB,
        t_cost: e2ee::ARGON2_T_COST,
        p_cost: e2ee::ARGON2_P_COST,
        vault_id_hex: hex::encode([0x3Au8; e2ee::VAULT_ID_LEN]),
        wrap_generation: 1,
        salt_b64: STANDARD.encode([0x4Bu8; e2ee::VAULT_SALT_LEN]),
        wrap_nonce_b64: STANDARD.encode([0x5Cu8; e2ee::XNONCE_LEN]),
        wrapped_master_key_b64: STANDARD
            .encode([0x6Du8; e2ee::MASTER_KEY_LEN + e2ee::AEAD_TAG_LEN]),
    };
    let valid_raw = serde_json::to_vec(&base).expect("serialize valid base manifest");
    assert!(VaultManifestV3::parse_and_validate(&valid_raw).is_ok());

    // Wrapping with wrap_generation == 0 is rejected before Argon2id runs.
    let err_zero = e2ee::wrap_vault_manifest(
        [0x3Au8; e2ee::VAULT_ID_LEN],
        0,
        &[0x11u8; e2ee::MASTER_KEY_LEN],
        PASS_V1,
    )
    .unwrap_err();
    assert_eq!(err_zero.code(), ErrorCode::CryptoFailed);

    let mutate = |f: fn(&mut VaultManifestV3)| {
        let mut m = base.clone();
        f(&mut m);
        m
    };

    let invalid_cases: [(&str, VaultManifestV3); 22] = [
        ("downgraded m_kib=1024", mutate(|m| m.m_kib = 1_024)),
        ("downgraded m_kib=65535", mutate(|m| m.m_kib = 65_535)),
        ("inflated m_kib=131072", mutate(|m| m.m_kib = 131_072)),
        ("downgraded t_cost=1", mutate(|m| m.t_cost = 1)),
        ("downgraded t_cost=2", mutate(|m| m.t_cost = 2)),
        ("inflated t_cost=4", mutate(|m| m.t_cost = 4)),
        ("downgraded p_cost=1", mutate(|m| m.p_cost = 1)),
        ("downgraded p_cost=2", mutate(|m| m.p_cost = 2)),
        ("inflated p_cost=8", mutate(|m| m.p_cost = 8)),
        (
            "wrong kdf=argon2i",
            mutate(|m| m.kdf = "argon2i".to_owned()),
        ),
        (
            "wrong kdf=argon2d",
            mutate(|m| m.kdf = "argon2d".to_owned()),
        ),
        ("wrong kdf=scrypt", mutate(|m| m.kdf = "scrypt".to_owned())),
        ("wrong version=0", mutate(|m| m.version = 0)),
        ("wrong version=2", mutate(|m| m.version = 2)),
        ("wrong version=4", mutate(|m| m.version = 4)),
        ("wrap_generation=0", mutate(|m| m.wrap_generation = 0)),
        (
            "short salt 16B",
            mutate(|m| m.salt_b64 = STANDARD.encode([0x4Bu8; 16])),
        ),
        (
            "long salt 33B",
            mutate(|m| m.salt_b64 = STANDARD.encode([0x4Bu8; 33])),
        ),
        (
            "short nonce 12B",
            mutate(|m| m.wrap_nonce_b64 = STANDARD.encode([0x5Cu8; 12])),
        ),
        (
            "long nonce 25B",
            mutate(|m| m.wrap_nonce_b64 = STANDARD.encode([0x5Cu8; 25])),
        ),
        (
            "wrapped key missing tag 32B",
            mutate(|m| m.wrapped_master_key_b64 = STANDARD.encode([0x6Du8; 32])),
        ),
        (
            "uppercase vault_id_hex",
            mutate(|m| m.vault_id_hex = m.vault_id_hex.to_ascii_uppercase()),
        ),
    ];

    for (label, invalid) in invalid_cases {
        assert_eq!(
            invalid.validate_strict().unwrap_err().code(),
            ErrorCode::CryptoFailed,
            "validate_strict must reject {label}"
        );
        // Also confirms unwrap_vault_manifest rejects pre-KDF without executing Argon2id.
        assert_eq!(
            e2ee::unwrap_vault_manifest(&invalid, PASS_V1)
                .unwrap_err()
                .code(),
            ErrorCode::CryptoFailed,
            "unwrap_vault_manifest must reject {label}"
        );
    }

    // Invalid base64 & short vault_id_hex rejected.
    let mut bad_b64 = base.clone();
    bad_b64.salt_b64 = "!!!not-valid-base64!!!".to_owned();
    assert_eq!(
        bad_b64.validate_strict().unwrap_err().code(),
        ErrorCode::CryptoFailed
    );
    let mut short_vid = base.clone();
    short_vid.vault_id_hex = "abcd".to_owned();
    assert_eq!(
        short_vid.validate_strict().unwrap_err().code(),
        ErrorCode::CryptoFailed
    );

    // Unknown JSON fields rejected by #[serde(deny_unknown_fields)].
    let mut val = serde_json::to_value(&base).expect("to json value");
    val.as_object_mut()
        .expect("json object")
        .insert("attacker_kdf_hint".to_owned(), serde_json::json!("none"));
    let with_extra = serde_json::to_vec(&val).expect("serialize extra field json");
    assert_eq!(
        VaultManifestV3::parse_and_validate(&with_extra)
            .unwrap_err()
            .code(),
        ErrorCode::CryptoFailed
    );

    // Oversized manifest JSON (> 64 KiB) rejected before JSON parsing.
    let mut oversized = valid_raw;
    oversized.resize(64 * 1024 + 1, b' ');
    assert_eq!(
        VaultManifestV3::parse_and_validate(&oversized)
            .unwrap_err()
            .code(),
        ErrorCode::CryptoFailed
    );
}

#[test]
fn vault_manifest_v3_canonical_87_byte_aad_and_tamper_rejection() {
    let vault_id = [0xA1u8; e2ee::VAULT_ID_LEN];
    let k_master = [0xC9u8; e2ee::MASTER_KEY_LEN];
    let sample_salt = [0xB2u8; e2ee::VAULT_SALT_LEN];

    // Exact 87-byte canonical AAD layout verification (Gate 1 M3).
    assert_eq!(e2ee::VAULT_AAD_LEN, 87);
    let aad = e2ee::canonical_vault_aad(&vault_id, 5, &sample_salt);
    assert_eq!(&aad[0..14], b"lumi:vault:v3\0");
    assert_eq!(&aad[14..18], &e2ee::VAULT_MANIFEST_VERSION.to_be_bytes());
    assert_eq!(aad[18], e2ee::VAULT_KDF_ALG_ID_ARGON2ID);
    assert_eq!(&aad[19..23], &e2ee::ARGON2_M_KIB.to_be_bytes());
    assert_eq!(&aad[23..27], &e2ee::ARGON2_T_COST.to_be_bytes());
    assert_eq!(&aad[27..31], &e2ee::ARGON2_P_COST.to_be_bytes());
    assert_eq!(&aad[31..35], &e2ee::ARGON2_OUT_LEN.to_be_bytes());
    assert_eq!(&aad[35..51], &vault_id);
    assert_eq!(&aad[51..55], &5u32.to_be_bytes());
    assert_eq!(&aad[55..87], &sample_salt);

    let mut other_vid = vault_id;
    other_vid[0] ^= 0x01;
    let mut other_salt = sample_salt;
    other_salt[31] ^= 0x01;
    assert_ne!(aad, e2ee::canonical_vault_aad(&other_vid, 5, &sample_salt));
    assert_ne!(aad, e2ee::canonical_vault_aad(&vault_id, 6, &sample_salt));
    assert_ne!(aad, e2ee::canonical_vault_aad(&vault_id, 5, &other_salt));

    // Real Argon2id + XChaCha20-Poly1305 wrap and unwrap roundtrip.
    let manifest =
        e2ee::wrap_vault_manifest(vault_id, 1, &k_master, PASS_V1).expect("wrap manifest");
    let (decoded, unwrapped) =
        e2ee::unwrap_vault_manifest(&manifest, PASS_V1).expect("unwrap intact manifest");
    assert_eq!(decoded.vault_id, vault_id);
    assert_eq!(decoded.wrap_generation, 1);
    assert_eq!(*unwrapped, k_master);

    // Wrong passphrase fails cleanly with CryptoFailed.
    assert_eq!(
        e2ee::unwrap_vault_manifest(&manifest, "wrong-passphrase-value")
            .unwrap_err()
            .code(),
        ErrorCode::CryptoFailed
    );

    // Mutating vault_id_hex, wrap_generation, or salt_b64 after wrapping fails unwrap.
    let mut bad_vid = manifest.clone();
    bad_vid.vault_id_hex = flip_first_hex_nibble(&bad_vid.vault_id_hex);
    assert_eq!(
        e2ee::unwrap_vault_manifest(&bad_vid, PASS_V1)
            .unwrap_err()
            .code(),
        ErrorCode::CryptoFailed
    );

    let mut bad_gen = manifest.clone();
    bad_gen.wrap_generation = 2;
    assert_eq!(
        e2ee::unwrap_vault_manifest(&bad_gen, PASS_V1)
            .unwrap_err()
            .code(),
        ErrorCode::CryptoFailed
    );

    let mut bad_salt = manifest.clone();
    bad_salt.salt_b64 = flip_b64_byte(&bad_salt.salt_b64, 0);
    assert_eq!(
        e2ee::unwrap_vault_manifest(&bad_salt, PASS_V1)
            .unwrap_err()
            .code(),
        ErrorCode::CryptoFailed
    );

    // Hold K_wrap constant to isolate pure XChaCha20-Poly1305 AAD binding for salt, vault_id,
    // wrap_generation, nonce, and ciphertext/tag bytes without redundant Argon2id calls.
    let k_wrap = e2ee::derive_wrap_key(PASS_V1, &decoded.salt).expect("derive k_wrap");
    let cipher = XChaCha20Poly1305::new_from_slice(k_wrap.as_slice()).expect("init aead");
    let intact_aad = e2ee::canonical_vault_aad(&decoded.vault_id, 1, &decoded.salt);
    let plain_ok = cipher
        .decrypt(
            XNonce::from_slice(&decoded.wrap_nonce),
            Payload {
                msg: &decoded.wrapped_master_key,
                aad: &intact_aad,
            },
        )
        .expect("decrypt with exact canonical AAD");
    assert_eq!(plain_ok.as_slice(), k_master.as_slice());

    let mut flipped_salt = decoded.salt;
    flipped_salt[15] ^= 0x80;
    let salt_aad = e2ee::canonical_vault_aad(&decoded.vault_id, 1, &flipped_salt);
    assert!(cipher
        .decrypt(
            XNonce::from_slice(&decoded.wrap_nonce),
            Payload {
                msg: &decoded.wrapped_master_key,
                aad: &salt_aad,
            },
        )
        .is_err());

    let mut flipped_nonce = decoded.wrap_nonce;
    flipped_nonce[0] ^= 0x40;
    assert!(cipher
        .decrypt(
            XNonce::from_slice(&flipped_nonce),
            Payload {
                msg: &decoded.wrapped_master_key,
                aad: &intact_aad,
            },
        )
        .is_err());

    let mut flipped_ct = decoded.wrapped_master_key;
    flipped_ct[flipped_ct.len() - 1] ^= 0x01;
    assert!(cipher
        .decrypt(
            XNonce::from_slice(&decoded.wrap_nonce),
            Payload {
                msg: &flipped_ct,
                aad: &intact_aad,
            },
        )
        .is_err());

    // Vault identity pinning & monotonic wrap_generation rollback check.
    let gen1 = ValidatedVaultManifest {
        vault_id,
        vault_id_hex: hex::encode(vault_id),
        wrap_generation: 1,
        salt: decoded.salt,
        wrap_nonce: decoded.wrap_nonce,
        wrapped_master_key: decoded.wrapped_master_key,
    };
    assert!(e2ee::verify_remote_vault_pin(&gen1, Some(&gen1.vault_id_hex), 1).is_ok());
    assert_eq!(
        e2ee::verify_remote_vault_pin(&gen1, Some(&gen1.vault_id_hex), 2)
            .unwrap_err()
            .code(),
        ErrorCode::CryptoFailed
    );
    assert_eq!(
        e2ee::verify_remote_vault_pin(&gen1, Some(&hex::encode(other_vid)), 1)
            .unwrap_err()
            .code(),
        ErrorCode::CryptoFailed
    );
}

// ==================== 2. LPK1 72-Byte Wire Format Red-Team Attacks ====================

#[test]
fn lpk1_multichunk_wire_format_adversarial_attacks() {
    assert_eq!(e2ee::LPK1_HEADER_LEN, 72);
    assert_eq!(e2ee::LPK1_AAD_LEN, 78);

    let (vault_id, k_master, keys) = test_vault_keys();
    let peer_a = [0x21u8; e2ee::PEER_ID_LEN];
    let peer_b = [0x22u8; e2ee::PEER_ID_LEN];
    let hmac_a = e2ee::compute_peer_hmac(&keys, &peer_a);
    let hmac_b = e2ee::compute_peer_hmac(&keys, &peer_b);
    assert_eq!(hmac_a.len(), 64);
    assert_ne!(hmac_a, hmac_b);

    let payload = multi_chunk_pack_payload();
    let sealed = e2ee::seal_lpk1_pack(&keys, &peer_a, 9, 1, &payload).expect("seal multi-chunk");
    let sealed_again =
        e2ee::seal_lpk1_pack(&keys, &peer_a, 9, 1, &payload).expect("seal second copy");
    assert_ne!(
        sealed.pack_id, sealed_again.pack_id,
        "every seal must mint a fresh CSPRNG pack_id"
    );
    assert!(
        sealed.total_chunks >= 3,
        "expected >= 3 chunks of 64 KiB, got {}",
        sealed.total_chunks
    );

    // Verify exact 72-byte wire header offsets.
    assert_eq!(&sealed.bytes[0..4], b"LPK1");
    assert_eq!(sealed.bytes[4], e2ee::LPK1_FLAG_DEFLATE);
    assert_eq!(&sealed.bytes[5..8], &[0, 0, 0]);
    assert_eq!(&sealed.bytes[8..24], &vault_id);
    assert_eq!(&sealed.bytes[24..40], &peer_a);
    assert_eq!(&sealed.bytes[40..56], &sealed.pack_id);
    assert_eq!(&sealed.bytes[56..64], &9u64.to_be_bytes());
    assert_eq!(&sealed.bytes[64..68], &1u32.to_be_bytes());
    assert_eq!(&sealed.bytes[68..72], &sealed.total_chunks.to_be_bytes());

    // Valid open succeeds, including inside a higher generation window (1 <= 3).
    let opened = e2ee::open_lpk1_pack(
        &keys,
        &vault_id,
        3,
        &hmac_a,
        &sealed.filename,
        &sealed.bytes,
    )
    .expect("open valid multi-chunk pack");
    assert_eq!(opened.header.pack_seq, 9);
    assert_eq!(opened.header.wrap_generation, 1);
    assert_eq!(opened.payload.events.len(), 1);
    assert_eq!(opened.payload.events[0].event_id, "ev-multichunk-1");

    // 2a. Bit-flip in chunk 0 ciphertext, chunk 1 ciphertext, final chunk, and Poly1305 tag.
    let frames = split_lpk1_chunk_frames(&sealed.bytes);
    let chunk0_body = e2ee::LPK1_HEADER_LEN + 4 + 17;
    let chunk1_body = e2ee::LPK1_HEADER_LEN + frames[0].len() + 4 + 17;
    let final_tag_byte = sealed.bytes.len() - 1;
    let chunk0_tag_byte = e2ee::LPK1_HEADER_LEN + frames[0].len() - 1;
    for offset in [chunk0_body, chunk0_tag_byte, chunk1_body, final_tag_byte] {
        let mut flipped = sealed.bytes.clone();
        flipped[offset] ^= 0x80;
        assert_eq!(
            e2ee::open_lpk1_pack(&keys, &vault_id, 1, &hmac_a, &sealed.filename, &flipped)
                .unwrap_err()
                .code(),
            ErrorCode::CryptoFailed,
            "bit-flip at offset {offset} must fail Poly1305 tag"
        );
    }

    // 2b. Swapping chunk 0 and chunk 1 fails chunk-index nonce/AAD binding.
    let mut swapped_frames = frames.clone();
    swapped_frames.swap(0, 1);
    let mut swapped = sealed.bytes[..e2ee::LPK1_HEADER_LEN].to_vec();
    for frame in &swapped_frames {
        swapped.extend_from_slice(frame);
    }
    assert_eq!(
        e2ee::open_lpk1_pack(&keys, &vault_id, 1, &hmac_a, &sealed.filename, &swapped)
            .unwrap_err()
            .code(),
        ErrorCode::CryptoFailed
    );

    // Duplicating chunk 0 over chunk 1 also fails chunk-index binding.
    let mut duplicated_frames = frames.clone();
    duplicated_frames[1] = frames[0].clone();
    let mut duplicated = sealed.bytes[..e2ee::LPK1_HEADER_LEN].to_vec();
    for frame in &duplicated_frames {
        duplicated.extend_from_slice(frame);
    }
    assert_eq!(
        e2ee::open_lpk1_pack(&keys, &vault_id, 1, &hmac_a, &sealed.filename, &duplicated)
            .unwrap_err()
            .code(),
        ErrorCode::CryptoFailed
    );

    // 2c. Tail chunk truncation (raw drop of 1 byte, drop final chunk, and drop final chunk
    //     with rewritten header total_chunks to forge is_final on the penultimate chunk).
    assert_eq!(
        e2ee::open_lpk1_pack(
            &keys,
            &vault_id,
            1,
            &hmac_a,
            &sealed.filename,
            &sealed.bytes[..sealed.bytes.len() - 1],
        )
        .unwrap_err()
        .code(),
        ErrorCode::CryptoFailed
    );

    let mut without_final = sealed.bytes[..e2ee::LPK1_HEADER_LEN].to_vec();
    for frame in &frames[..frames.len() - 1] {
        without_final.extend_from_slice(frame);
    }
    assert_eq!(
        e2ee::open_lpk1_pack(
            &keys,
            &vault_id,
            1,
            &hmac_a,
            &sealed.filename,
            &without_final,
        )
        .unwrap_err()
        .code(),
        ErrorCode::CryptoFailed
    );

    let mut forged_final = without_final;
    let reduced_count = (frames.len() - 1) as u32;
    forged_final[68..72].copy_from_slice(&reduced_count.to_be_bytes());
    assert_eq!(
        e2ee::open_lpk1_pack(
            &keys,
            &vault_id,
            1,
            &hmac_a,
            &sealed.filename,
            &forged_final,
        )
        .unwrap_err()
        .code(),
        ErrorCode::CryptoFailed
    );

    // 2d. Appending 1 trailing byte or an extra frame fails.
    for extra in [0x00u8, 0xFFu8] {
        let mut trailing = sealed.bytes.clone();
        trailing.push(extra);
        assert_eq!(
            e2ee::open_lpk1_pack(&keys, &vault_id, 1, &hmac_a, &sealed.filename, &trailing)
                .unwrap_err()
                .code(),
            ErrorCode::CryptoFailed
        );
    }

    // 2e. Transplanting peer_id, pack_seq, pack_id, and wrap_generation in the 72-byte header.
    //     Supply matching caller-side expected peer_hmac / filename / wrap window so pre-checks
    //     pass and the 78-byte AEAD AAD authentication itself must reject the transplant.
    let mut bad_peer = sealed.bytes.clone();
    bad_peer[24..40].copy_from_slice(&peer_b);
    assert_eq!(
        e2ee::open_lpk1_pack(&keys, &vault_id, 1, &hmac_a, &sealed.filename, &bad_peer)
            .unwrap_err()
            .code(),
        ErrorCode::CryptoFailed
    );
    assert_eq!(
        e2ee::open_lpk1_pack(&keys, &vault_id, 1, &hmac_b, &sealed.filename, &bad_peer)
            .unwrap_err()
            .code(),
        ErrorCode::CryptoFailed
    );

    let mut bad_seq = sealed.bytes.clone();
    bad_seq[56..64].copy_from_slice(&10u64.to_be_bytes());
    let seq10_name = e2ee::format_pack_filename(10, &sealed.pack_id);
    assert_eq!(
        e2ee::open_lpk1_pack(&keys, &vault_id, 1, &hmac_a, &sealed.filename, &bad_seq)
            .unwrap_err()
            .code(),
        ErrorCode::CryptoFailed
    );
    assert_eq!(
        e2ee::open_lpk1_pack(&keys, &vault_id, 1, &hmac_a, &seq10_name, &bad_seq)
            .unwrap_err()
            .code(),
        ErrorCode::CryptoFailed
    );

    let mut other_pack_id = sealed.pack_id;
    other_pack_id[0] ^= 0x01;
    let mut bad_id = sealed.bytes.clone();
    bad_id[40..56].copy_from_slice(&other_pack_id);
    let other_id_name = e2ee::format_pack_filename(9, &other_pack_id);
    assert_eq!(
        e2ee::open_lpk1_pack(&keys, &vault_id, 1, &hmac_a, &other_id_name, &bad_id)
            .unwrap_err()
            .code(),
        ErrorCode::CryptoFailed
    );

    let mut bad_gen = sealed.bytes.clone();
    bad_gen[64..68].copy_from_slice(&2u32.to_be_bytes());
    assert_eq!(
        e2ee::open_lpk1_pack(&keys, &vault_id, 2, &hmac_a, &sealed.filename, &bad_gen)
            .unwrap_err()
            .code(),
        ErrorCode::CryptoFailed
    );

    // Header magic, flags, reserved, vault_id, total_chunks bounds, and truncation checks.
    type HeaderAttackCase = (&'static str, fn(&mut Vec<u8>));
    let header_attacks: [HeaderAttackCase; 7] = [
        ("bad magic", |b| b[0] = b'X'),
        ("bad flags", |b| b[4] = 0x02),
        ("non-zero reserved", |b| b[6] = 0x01),
        ("bad vault_id", |b| b[8] ^= 0x01),
        ("total_chunks=0", |b| {
            b[68..72].copy_from_slice(&0u32.to_be_bytes());
        }),
        ("total_chunks>max", |b| {
            b[68..72].copy_from_slice(&(e2ee::LPK1_MAX_TOTAL_CHUNKS + 1).to_be_bytes());
        }),
        ("truncated header", |b| {
            b.truncate(e2ee::LPK1_HEADER_LEN - 1)
        }),
    ];
    for (label, edit) in header_attacks {
        let mut mutated = sealed.bytes.clone();
        edit(&mut mutated);
        assert_eq!(
            e2ee::open_lpk1_pack(&keys, &vault_id, 1, &hmac_a, &sealed.filename, &mutated)
                .unwrap_err()
                .code(),
            ErrorCode::CryptoFailed,
            "LPK1 header attack '{label}' must fail"
        );
    }

    // 2f. wrap_generation == 0 and wrap_generation > current_wrap_gen rejected.
    let small_payload = E2eePackPayload {
        events: vec![sample_event(1, "ev-small", "doc-small", "tiny")],
        raw_commands: BTreeMap::new(),
    };
    assert_eq!(
        e2ee::seal_lpk1_pack(&keys, &peer_a, 1, 0, &small_payload)
            .unwrap_err()
            .code(),
        ErrorCode::CryptoFailed
    );

    let mut patched_gen_zero = sealed.bytes.clone();
    patched_gen_zero[64..68].copy_from_slice(&0u32.to_be_bytes());
    assert_eq!(
        e2ee::open_lpk1_pack(
            &keys,
            &vault_id,
            1,
            &hmac_a,
            &sealed.filename,
            &patched_gen_zero,
        )
        .unwrap_err()
        .code(),
        ErrorCode::CryptoFailed
    );

    assert_eq!(
        e2ee::open_lpk1_pack(
            &keys,
            &vault_id,
            0,
            &hmac_a,
            &sealed.filename,
            &sealed.bytes,
        )
        .unwrap_err()
        .code(),
        ErrorCode::CryptoFailed
    );

    let sealed_gen3 =
        e2ee::seal_lpk1_pack(&keys, &peer_a, 2, 3, &small_payload).expect("seal gen 3");
    assert_eq!(
        e2ee::open_lpk1_pack(
            &keys,
            &vault_id,
            2,
            &hmac_a,
            &sealed_gen3.filename,
            &sealed_gen3.bytes,
        )
        .unwrap_err()
        .code(),
        ErrorCode::CryptoFailed
    );

    // Wrong master key & non-canonical filenames rejected.
    let wrong_keys =
        E2eeVaultKeys::derive(vault_id, &[0x99u8; e2ee::MASTER_KEY_LEN]).expect("wrong keys");
    let wrong_hmac = e2ee::compute_peer_hmac(&wrong_keys, &peer_a);
    assert_eq!(
        e2ee::open_lpk1_pack(
            &wrong_keys,
            &vault_id,
            1,
            &wrong_hmac,
            &sealed.filename,
            &sealed.bytes,
        )
        .unwrap_err()
        .code(),
        ErrorCode::CryptoFailed
    );

    let upper_stem = sealed
        .filename
        .strip_suffix(".lpk")
        .expect("lpk filename suffix")
        .to_ascii_uppercase();
    let upper_name = format!("{upper_stem}.lpk");
    assert_eq!(
        e2ee::open_lpk1_pack(&keys, &vault_id, 1, &hmac_a, &upper_name, &sealed.bytes)
            .unwrap_err()
            .code(),
        ErrorCode::CryptoFailed
    );
    let traversal_name = format!("../{}", sealed.filename);
    assert_eq!(
        e2ee::open_lpk1_pack(&keys, &vault_id, 1, &hmac_a, &traversal_name, &sealed.bytes)
            .unwrap_err()
            .code(),
        ErrorCode::CryptoFailed
    );

    // 2g. Bounded deflate inflation guard (9 MiB bomb inside a validly authenticated 1-chunk pack).
    let probe_id = [0xAAu8; e2ee::PACK_ID_LEN];
    let probe_name = e2ee::format_pack_filename(1, &probe_id);
    let probe_wire = seal_manual_single_chunk_lpk1(
        &vault_id,
        &k_master,
        &peer_a,
        &probe_id,
        1,
        1,
        br#"{"events":[],"raw_commands":{}}"#,
    );
    let probe_opened = e2ee::open_lpk1_pack(&keys, &vault_id, 1, &hmac_a, &probe_name, &probe_wire)
        .expect("manual helper matches LPK1 wire format");
    assert!(probe_opened.payload.events.is_empty());

    let bomb_id = [0xBBu8; e2ee::PACK_ID_LEN];
    let bomb_name = e2ee::format_pack_filename(2, &bomb_id);
    let bomb_plain = vec![b'A'; e2ee::LPK1_MAX_UNCOMPRESSED_BYTES + 1024 * 1024];
    let bomb_wire =
        seal_manual_single_chunk_lpk1(&vault_id, &k_master, &peer_a, &bomb_id, 2, 1, &bomb_plain);
    assert_eq!(
        e2ee::open_lpk1_pack(&keys, &vault_id, 1, &hmac_a, &bomb_name, &bomb_wire)
            .unwrap_err()
            .code(),
        ErrorCode::CryptoFailed
    );
}

// ==================== 3. LBLOB1 84-Byte Wire Format & Opacity ====================

#[test]
fn lblob1_multiframe_opacity_oom_guard_and_tamper_attacks() {
    assert_eq!(e2ee::LBLOB1_HEADER_LEN, 84);
    assert_eq!(e2ee::LBLOB1_FRAME_PLAINTEXT_LEN, 262_144);

    let (vault_id, _, keys) = test_vault_keys();
    // 800 KiB + 19 B (> 600 KiB) -> 4 frames: 256 KiB + 256 KiB + 256 KiB + (32 KiB + 19 B).
    let plaintext = pseudo_random_bytes(800 * 1024 + 19, 0xBEEF_CAFE_0011_2233);
    let enc = e2ee::encrypt_lblob1(&keys, 1, &plaintext).expect("encrypt >600 KiB blob");
    assert_eq!(enc.total_frames, 4);

    // Exact 84-byte wire header layout.
    assert_eq!(&enc.bytes[0..4], b"LBL1");
    assert_eq!(&enc.bytes[4..20], &vault_id);
    assert_eq!(&enc.bytes[20..52], &enc.blob_path_hmac);
    assert_eq!(
        enc.blob_path_hmac,
        e2ee::blob_path_hmac_bytes(&keys, &enc.plaintext_sha256)
    );
    assert_eq!(&enc.bytes[68..76], &(plaintext.len() as u64).to_be_bytes());
    assert_eq!(&enc.bytes[76..80], &4u32.to_be_bytes());
    assert_eq!(&enc.bytes[80..84], &1u32.to_be_bytes());

    // Gate 1 H4: raw plaintext_sha256 bytes and hex MUST NOT appear anywhere in wire output.
    assert_ne!(enc.blob_path_hmac, enc.plaintext_sha256);
    assert!(
        !contains_subslice(&enc.bytes, &enc.plaintext_sha256),
        "raw 32-byte plaintext SHA-256 leaked into LBLOB1 wire output"
    );
    assert!(
        !contains_subslice(&enc.bytes, enc.plaintext_sha256_hex.as_bytes()),
        "hex plaintext SHA-256 leaked into LBLOB1 wire output"
    );

    // Same plaintext produces identical opaque blob_path_hmac (dedup) but fresh nonce_seed.
    let enc_second = e2ee::encrypt_lblob1(&keys, 1, &plaintext).expect("encrypt second copy");
    assert_eq!(enc.blob_path_hmac, enc_second.blob_path_hmac);
    assert_ne!(&enc.bytes[52..68], &enc_second.bytes[52..68]);
    assert_ne!(enc.bytes, enc_second.bytes);

    // Different vault key produces distinct blob_path_hmac (no cross-vault correlation).
    let other_keys =
        E2eeVaultKeys::derive(vault_id, &[0x77u8; e2ee::MASTER_KEY_LEN]).expect("other keys");
    assert_ne!(
        enc.blob_path_hmac,
        e2ee::blob_path_hmac_bytes(&other_keys, &enc.plaintext_sha256)
    );

    // Roundtrip decrypt succeeds across current and higher generation windows.
    let decrypted = e2ee::decrypt_lblob1(&keys, &vault_id, 2, &enc.plaintext_sha256, &enc.bytes)
        .expect("decrypt 4-frame blob");
    assert_eq!(decrypted, plaintext);

    // Bit-flips in frame 0, frame 2, and final Poly1305 tag fail.
    let frames = split_lblob1_frames(&enc.bytes);
    assert_eq!(frames.len(), 4);
    let f_stride = frames[0].len();
    for offset in [
        e2ee::LBLOB1_HEADER_LEN + 4 + 13,
        e2ee::LBLOB1_HEADER_LEN + f_stride - 1,
        e2ee::LBLOB1_HEADER_LEN + 2 * f_stride + 4 + 13,
        enc.bytes.len() - 1,
    ] {
        let mut flipped = enc.bytes.clone();
        flipped[offset] ^= 0x01;
        assert_eq!(
            e2ee::decrypt_lblob1(&keys, &vault_id, 1, &enc.plaintext_sha256, &flipped)
                .unwrap_err()
                .code(),
            ErrorCode::CryptoFailed
        );
    }

    // Frame reordering (swap 0<->1, swap 1<->2, duplicate 0->1) rejected by frame_index nonce/AAD.
    for (a, b) in [(0usize, 1usize), (1usize, 2usize)] {
        let mut reordered_frames = frames.clone();
        reordered_frames.swap(a, b);
        let mut reordered = enc.bytes[..e2ee::LBLOB1_HEADER_LEN].to_vec();
        for frame in &reordered_frames {
            reordered.extend_from_slice(frame);
        }
        assert_eq!(
            e2ee::decrypt_lblob1(&keys, &vault_id, 1, &enc.plaintext_sha256, &reordered)
                .unwrap_err()
                .code(),
            ErrorCode::CryptoFailed
        );
    }
    let mut dup_frames = frames.clone();
    dup_frames[1] = frames[0].clone();
    let mut dup = enc.bytes[..e2ee::LBLOB1_HEADER_LEN].to_vec();
    for frame in &dup_frames {
        dup.extend_from_slice(frame);
    }
    assert_eq!(
        e2ee::decrypt_lblob1(&keys, &vault_id, 1, &enc.plaintext_sha256, &dup)
            .unwrap_err()
            .code(),
        ErrorCode::CryptoFailed
    );

    // Tail frame truncation: 1 byte, full final frame, AND rewritten header so wire length matches
    // (proving 77-byte per-frame AAD catches forged is_final / plaintext_len / total_frames).
    assert_eq!(
        e2ee::decrypt_lblob1(
            &keys,
            &vault_id,
            1,
            &enc.plaintext_sha256,
            &enc.bytes[..enc.bytes.len() - 1],
        )
        .unwrap_err()
        .code(),
        ErrorCode::CryptoFailed
    );
    let mut dropped_tail = enc.bytes[..e2ee::LBLOB1_HEADER_LEN].to_vec();
    for frame in &frames[..3] {
        dropped_tail.extend_from_slice(frame);
    }
    assert_eq!(
        e2ee::decrypt_lblob1(&keys, &vault_id, 1, &enc.plaintext_sha256, &dropped_tail)
            .unwrap_err()
            .code(),
        ErrorCode::CryptoFailed
    );
    let forged_plain_len = (3 * e2ee::LBLOB1_FRAME_PLAINTEXT_LEN) as u64;
    dropped_tail[68..76].copy_from_slice(&forged_plain_len.to_be_bytes());
    dropped_tail[76..80].copy_from_slice(&3u32.to_be_bytes());
    assert_eq!(
        e2ee::decrypt_lblob1(&keys, &vault_id, 1, &enc.plaintext_sha256, &dropped_tail)
            .unwrap_err()
            .code(),
        ErrorCode::CryptoFailed
    );

    // Trailing byte injection rejected.
    let mut trailing_one = enc.bytes.clone();
    trailing_one.push(0x01);
    assert_eq!(
        e2ee::decrypt_lblob1(&keys, &vault_id, 1, &enc.plaintext_sha256, &trailing_one)
            .unwrap_err()
            .code(),
        ErrorCode::CryptoFailed
    );
    let mut trailing_many = enc.bytes.clone();
    trailing_many.extend_from_slice(&[0xEEu8; 32]);
    assert_eq!(
        e2ee::decrypt_lblob1(&keys, &vault_id, 1, &enc.plaintext_sha256, &trailing_many)
            .unwrap_err()
            .code(),
        ErrorCode::CryptoFailed
    );

    // Fake inflated plaintext_len OOM guard on small truncated payload.
    for (fake_len, fake_frames) in [
        (e2ee::LBLOB1_MAX_PLAINTEXT_BYTES, 800u32),
        (e2ee::LBLOB1_MAX_PLAINTEXT_BYTES + 1, 801u32),
        (u64::MAX, u32::MAX),
    ] {
        let mut oom_probe = enc.bytes[..e2ee::LBLOB1_HEADER_LEN + 24].to_vec();
        oom_probe[68..76].copy_from_slice(&fake_len.to_be_bytes());
        oom_probe[76..80].copy_from_slice(&fake_frames.to_be_bytes());
        assert_eq!(
            e2ee::decrypt_lblob1(&keys, &vault_id, 1, &enc.plaintext_sha256, &oom_probe)
                .unwrap_err()
                .code(),
            ErrorCode::CryptoFailed
        );
    }

    // Cross-blob ciphertext swap attack:
    // (1) Raw swap rejected by header blob_path_hmac check.
    // (2) Swap WITH transplanted blob_path_hmac in header [20..52] still rejected by 77-byte AAD!
    let other_plain = pseudo_random_bytes(800 * 1024 + 19, 0x9988_7766_5544_3322);
    let other_enc = e2ee::encrypt_lblob1(&keys, 1, &other_plain).expect("encrypt blob B");
    assert_ne!(enc.plaintext_sha256, other_enc.plaintext_sha256);
    assert_eq!(
        e2ee::decrypt_lblob1(&keys, &vault_id, 1, &enc.plaintext_sha256, &other_enc.bytes)
            .unwrap_err()
            .code(),
        ErrorCode::CryptoFailed
    );
    let mut transplanted_swap = other_enc.bytes.clone();
    transplanted_swap[20..52].copy_from_slice(&enc.blob_path_hmac);
    assert_eq!(
        e2ee::decrypt_lblob1(
            &keys,
            &vault_id,
            1,
            &enc.plaintext_sha256,
            &transplanted_swap,
        )
        .unwrap_err()
        .code(),
        ErrorCode::CryptoFailed
    );

    // Header field mutations & wrap_generation boundary checks.
    assert_eq!(
        e2ee::encrypt_lblob1(&keys, 0, b"invalid gen")
            .unwrap_err()
            .code(),
        ErrorCode::CryptoFailed
    );
    let mut gen2_tamper = enc.bytes.clone();
    gen2_tamper[80..84].copy_from_slice(&2u32.to_be_bytes());
    assert_eq!(
        e2ee::decrypt_lblob1(&keys, &vault_id, 2, &enc.plaintext_sha256, &gen2_tamper)
            .unwrap_err()
            .code(),
        ErrorCode::CryptoFailed
    );
    let mut gen0_tamper = enc.bytes.clone();
    gen0_tamper[80..84].copy_from_slice(&0u32.to_be_bytes());
    assert_eq!(
        e2ee::decrypt_lblob1(&keys, &vault_id, 2, &enc.plaintext_sha256, &gen0_tamper)
            .unwrap_err()
            .code(),
        ErrorCode::CryptoFailed
    );
    let future_blob = e2ee::encrypt_lblob1(&keys, 3, b"future generation").expect("encrypt gen3");
    assert_eq!(
        e2ee::decrypt_lblob1(
            &keys,
            &vault_id,
            2,
            &future_blob.plaintext_sha256,
            &future_blob.bytes,
        )
        .unwrap_err()
        .code(),
        ErrorCode::CryptoFailed
    );
    assert_eq!(
        e2ee::decrypt_lblob1(&keys, &vault_id, 0, &enc.plaintext_sha256, &enc.bytes)
            .unwrap_err()
            .code(),
        ErrorCode::CryptoFailed
    );

    let mut bad_nonce = enc.bytes.clone();
    bad_nonce[52] ^= 0x10;
    assert_eq!(
        e2ee::decrypt_lblob1(&keys, &vault_id, 1, &enc.plaintext_sha256, &bad_nonce)
            .unwrap_err()
            .code(),
        ErrorCode::CryptoFailed
    );
    let mut bad_magic = enc.bytes.clone();
    bad_magic[3] = b'2';
    assert_eq!(
        e2ee::decrypt_lblob1(&keys, &vault_id, 1, &enc.plaintext_sha256, &bad_magic)
            .unwrap_err()
            .code(),
        ErrorCode::CryptoFailed
    );
    let mut bad_vid = enc.bytes.clone();
    bad_vid[4] ^= 0xFF;
    assert_eq!(
        e2ee::decrypt_lblob1(&keys, &vault_id, 1, &enc.plaintext_sha256, &bad_vid)
            .unwrap_err()
            .code(),
        ErrorCode::CryptoFailed
    );
    assert_eq!(
        e2ee::decrypt_lblob1(
            &keys,
            &vault_id,
            1,
            &enc.plaintext_sha256,
            &enc.bytes[..e2ee::LBLOB1_HEADER_LEN - 1],
        )
        .unwrap_err()
        .code(),
        ErrorCode::CryptoFailed
    );
    assert_eq!(
        e2ee::decrypt_lblob1(&other_keys, &vault_id, 1, &enc.plaintext_sha256, &enc.bytes)
            .unwrap_err()
            .code(),
        ErrorCode::CryptoFailed
    );

    // Exact frame boundary (512 KiB = 2 frames) and empty 0-byte blob (1 authenticated frame).
    let exact = pseudo_random_bytes(2 * e2ee::LBLOB1_FRAME_PLAINTEXT_LEN, 0x4242);
    let enc_exact = e2ee::encrypt_lblob1(&keys, 1, &exact).expect("encrypt 512 KiB exact");
    assert_eq!(enc_exact.total_frames, 2);
    assert_eq!(
        e2ee::decrypt_lblob1(
            &keys,
            &vault_id,
            1,
            &enc_exact.plaintext_sha256,
            &enc_exact.bytes,
        )
        .expect("decrypt 512 KiB exact"),
        exact
    );
    let enc_empty = e2ee::encrypt_lblob1(&keys, 1, &[]).expect("encrypt empty blob");
    assert_eq!(enc_empty.total_frames, 1);
    assert!(e2ee::decrypt_lblob1(
        &keys,
        &vault_id,
        1,
        &enc_empty.plaintext_sha256,
        &enc_empty.bytes,
    )
    .expect("decrypt empty blob")
    .is_empty());
}

// ==================== 4. Signed PeerHeadManifest Forgery & Replay ====================

#[test]
fn peer_head_manifest_hmac_forgery_and_cross_peer_transplant() {
    let (vault_id, _, keys) = test_vault_keys();
    let peer_a = [0x61u8; e2ee::PEER_ID_LEN];
    let peer_b = [0x62u8; e2ee::PEER_ID_LEN];
    let hmac_a = e2ee::compute_peer_hmac(&keys, &peer_a);
    let hmac_b = e2ee::compute_peer_hmac(&keys, &peer_b);
    let pack_id = [0x9Au8; e2ee::PACK_ID_LEN];

    let head = e2ee::build_peer_head_manifest(&keys, &peer_a, 12, &pack_id, 1_740_000_000_000);
    let raw = serde_json::to_vec(&head).expect("serialize head.json");

    let verified =
        e2ee::verify_peer_head_manifest(&keys, &vault_id, &hmac_a, &raw).expect("verify head");
    assert_eq!(verified, head);

    // Valid head.json transplanted under another peer's HMAC directory fails verify_peer_hmac_ct.
    assert_eq!(
        e2ee::verify_peer_head_manifest(&keys, &vault_id, &hmac_b, &raw)
            .unwrap_err()
            .code(),
        ErrorCode::CryptoFailed
    );

    // Tampering any signed field fails constant-time k_head_mac verification.
    let mutate = |f: fn(&mut PeerHeadManifest)| {
        let mut h = head.clone();
        f(&mut h);
        serde_json::to_vec(&h).expect("serialize tampered head")
    };

    let tampered_for_a: [(&str, Vec<u8>); 12] = [
        (
            "rollback latest_pack_seq",
            mutate(|h| h.latest_pack_seq = 11),
        ),
        (
            "inflate latest_pack_seq",
            mutate(|h| h.latest_pack_seq = 13),
        ),
        ("zero latest_pack_seq", mutate(|h| h.latest_pack_seq = 0)),
        (
            "max latest_pack_seq",
            mutate(|h| h.latest_pack_seq = u64::MAX),
        ),
        (
            "flipped latest_pack_id_hex",
            mutate(|h| h.latest_pack_id_hex = flip_first_hex_nibble(&h.latest_pack_id_hex)),
        ),
        (
            "uppercase latest_pack_id_hex",
            mutate(|h| h.latest_pack_id_hex = h.latest_pack_id_hex.to_ascii_uppercase()),
        ),
        (
            "flipped peer_id_hex",
            mutate(|h| h.peer_id_hex = flip_first_hex_nibble(&h.peer_id_hex)),
        ),
        (
            "flipped vault_id_hex",
            mutate(|h| h.vault_id_hex = flip_first_hex_nibble(&h.vault_id_hex)),
        ),
        ("shifted updated_at +1", mutate(|h| h.updated_at += 1)),
        (
            "flipped mac_hex",
            mutate(|h| h.mac_hex = flip_first_hex_nibble(&h.mac_hex)),
        ),
        ("zeroed mac_hex", mutate(|h| h.mac_hex = "0".repeat(64))),
        (
            "uppercase mac_hex",
            mutate(|h| h.mac_hex = h.mac_hex.to_ascii_uppercase()),
        ),
    ];

    for (label, tampered_bytes) in tampered_for_a {
        assert_eq!(
            e2ee::verify_peer_head_manifest(&keys, &vault_id, &hmac_a, &tampered_bytes)
                .unwrap_err()
                .code(),
            ErrorCode::CryptoFailed,
            "tampered head.json ({label}) must be rejected"
        );
    }

    // Even when attacker swaps peer_id_hex -> peer_b AND verifies against hmac_b (bypassing
    // verify_peer_hmac_ct), the k_head_mac HMAC rejects the forged peer_id_hex.
    let mut forged_peer_b = head.clone();
    forged_peer_b.peer_id_hex = hex::encode(peer_b);
    let forged_peer_b_raw = serde_json::to_vec(&forged_peer_b).expect("serialize forged peer_b");
    assert_eq!(
        e2ee::verify_peer_head_manifest(&keys, &vault_id, &hmac_b, &forged_peer_b_raw)
            .unwrap_err()
            .code(),
        ErrorCode::CryptoFailed
    );

    // Unknown JSON field rejected (#[serde(deny_unknown_fields)]).
    let mut val = serde_json::to_value(&head).expect("head value");
    val.as_object_mut()
        .expect("head object")
        .insert("rollback".to_owned(), serde_json::json!(true));
    let extra_raw = serde_json::to_vec(&val).expect("serialize extra");
    assert_eq!(
        e2ee::verify_peer_head_manifest(&keys, &vault_id, &hmac_a, &extra_raw)
            .unwrap_err()
            .code(),
        ErrorCode::CryptoFailed
    );

    // Oversized head.json (> 64 KiB) rejected.
    let mut oversized = raw.clone();
    oversized.resize(64 * 1024 + 1, b' ');
    assert_eq!(
        e2ee::verify_peer_head_manifest(&keys, &vault_id, &hmac_a, &oversized)
            .unwrap_err()
            .code(),
        ErrorCode::CryptoFailed
    );

    // Wrong vault key fails verification.
    let wrong_keys =
        E2eeVaultKeys::derive(vault_id, &[0x33u8; e2ee::MASTER_KEY_LEN]).expect("wrong keys");
    let wrong_hmac_a = e2ee::compute_peer_hmac(&wrong_keys, &peer_a);
    assert_eq!(
        e2ee::verify_peer_head_manifest(&wrong_keys, &vault_id, &wrong_hmac_a, &raw)
            .unwrap_err()
            .code(),
        ErrorCode::CryptoFailed
    );
}

#[tokio::test]
async fn coordinator_rejects_forged_head_pack_and_blob_and_survives_stale_head_replay() {
    let mem = Arc::new(MemoryObjectStore::new());
    let backend: Arc<dyn ObjectStoreBackend> = mem.clone();
    let dev_a = TestDevice::new("head_dev_a", Arc::clone(&backend));
    let dev_b = TestDevice::new("head_dev_b", Arc::clone(&backend));

    let status_a = dev_a
        .configure("head-replay-ns", PASS_V1)
        .await
        .expect("configure dev_a");
    let _ = dev_b
        .configure("head-replay-ns", PASS_V1)
        .await
        .expect("configure dev_b");

    let (_, keys) = dev_a.cached_vault_keys();
    let peer_a_id = decode_hex_array::<{ e2ee::PEER_ID_LEN }>(
        status_a.local_peer_id.as_deref().expect("peer_a id"),
    );
    let hmac_a = e2ee::compute_peer_hmac(&keys, &peer_a_id);
    let head_key_a = e2ee::format_peer_head_key(&hmac_a);

    // Push pack 1 and snapshot its authentic signed head.json.
    dev_a
        .store
        .commit_events(
            EventActor::User,
            &[sample_ingest_command("doc-replay-1", "Pack One", "alpha")],
        )
        .expect("commit doc 1");
    let rep_a1 = dev_a.sync_now().await.expect("sync pack 1");
    assert_eq!(rep_a1.pushed_packs, 1);
    let stale_head_v1 = mem
        .get_object(&head_key_a)
        .await
        .expect("read head v1")
        .expect("head v1 exists");

    // Push pack 2 and snapshot its authentic signed head.json.
    dev_a
        .store
        .commit_events(
            EventActor::User,
            &[sample_ingest_command("doc-replay-2", "Pack Two", "beta")],
        )
        .expect("commit doc 2");
    let rep_a2 = dev_a.sync_now().await.expect("sync pack 2");
    assert_eq!(rep_a2.pushed_packs, 1);
    let head_v2 = mem
        .get_object(&head_key_a)
        .await
        .expect("read head v2")
        .expect("head v2 exists");

    // 1. Stale valid head.json replay cannot hide pack 2 because packs/ listing is source of truth.
    mem.put_object(&head_key_a, stale_head_v1, "application/json")
        .await
        .expect("replay stale head v1");
    let rep_b1 = dev_b
        .sync_now()
        .await
        .expect("sync despite stale head.json");
    assert_eq!(rep_b1.pulled_packs, 2);
    assert!(dev_b
        .store
        .get_document("doc-replay-1")
        .expect("get doc 1")
        .is_some());
    assert!(dev_b
        .store
        .get_document("doc-replay-2")
        .expect("get doc 2")
        .is_some());

    // 2. Tampering latest_pack_seq inside remote head.json causes CryptoFailed on sync.
    let mut forged: PeerHeadManifest = serde_json::from_slice(&head_v2).expect("parse head v2");
    forged.latest_pack_seq = 99;
    mem.put_object(
        &head_key_a,
        serde_json::to_vec(&forged).expect("serialize forged head"),
        "application/json",
    )
    .await
    .expect("plant forged head");
    assert_eq!(
        dev_b.sync_now().await.unwrap_err().code(),
        ErrorCode::CryptoFailed
    );

    // 3. Transplanting authentic head.json under another peer_hmac directory causes CryptoFailed.
    mem.put_object(&head_key_a, head_v2.clone(), "application/json")
        .await
        .expect("restore head v2");
    let bogus_peer_hmac = e2ee::compute_peer_hmac(&keys, &[0xEEu8; e2ee::PEER_ID_LEN]);
    let transplanted_key = e2ee::format_peer_head_key(&bogus_peer_hmac);
    mem.put_object(&transplanted_key, head_v2, "application/json")
        .await
        .expect("plant transplanted head");
    assert_eq!(
        dev_b.sync_now().await.unwrap_err().code(),
        ErrorCode::CryptoFailed
    );
    assert!(mem.delete_object(&transplanted_key));

    // 4. Tampering a remote LPK1 pack fails cleanly without applying events or recording processed.
    dev_a
        .store
        .commit_events(
            EventActor::User,
            &[sample_ingest_command("doc-replay-3", "Pack Three", "gamma")],
        )
        .expect("commit doc 3");
    let _ = dev_a.sync_now().await.expect("sync pack 3");
    let pack3_prefix = format!("peers/{hmac_a}/packs/0000000000000003_");
    let pack3_key = mem
        .list_prefix(&pack3_prefix)
        .await
        .expect("list pack 3")
        .into_iter()
        .next()
        .expect("pack 3 present")
        .key;
    assert!(mem.tamper_bytes(&pack3_key, |b| b[e2ee::LPK1_HEADER_LEN + 10] ^= 0x40));
    assert_eq!(
        dev_b.sync_now().await.unwrap_err().code(),
        ErrorCode::CryptoFailed
    );
    assert!(dev_b
        .store
        .get_document("doc-replay-3")
        .expect("get doc 3")
        .is_none());
    let processed_seq3: i64 = dev_b
        .store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM e2ee_processed_packs WHERE pack_seq = 3",
                [],
                |r| r.get(0),
            )
            .map_err(Into::into)
        })
        .expect("count processed seq 3");
    assert_eq!(processed_seq3, 0);

    // Restore pack 3 integrity and verify sync recovers cleanly.
    assert!(mem.tamper_bytes(&pack3_key, |b| b[e2ee::LPK1_HEADER_LEN + 10] ^= 0x40));
    let rep_b2 = dev_b.sync_now().await.expect("sync restored pack 3");
    assert_eq!(rep_b2.pulled_packs, 1);
    assert!(dev_b
        .store
        .get_document("doc-replay-3")
        .expect("get doc 3 after heal")
        .is_some());

    // 5. Tampering a remote LBLOB1 object prevents writing corrupted bytes into local CAS.
    let md_bytes: &[u8] = b"# Tamper Target\n\nAuthenticated blob body for healing verification.";
    let imported = import_library_file(
        &dev_a.store,
        &dev_a.cas,
        &ImportLibraryFileRequest {
            filename: "tamper-target.md".to_owned(),
            mime: Some("text/markdown".to_owned()),
            data_base64: Some(STANDARD.encode(md_bytes)),
            blob_sha256: None,
            title_override: None,
            author_override: None,
            folder: None,
        },
    )
    .expect("import markdown");
    let md_sha = imported.blob_sha256.expect("markdown blob sha256");
    let md_sha_arr = decode_hex_array::<{ e2ee::SHA256_LEN }>(&md_sha);
    let blob_key = e2ee::format_blob_object_key(&e2ee::blob_path_hmac_hex(&keys, &md_sha_arr));
    let rep_a4 = dev_a.sync_now().await.expect("upload markdown blob");
    assert_eq!(rep_a4.uploaded_blobs, 1);

    assert!(mem.tamper_bytes(&blob_key, |b| b[e2ee::LBLOB1_HEADER_LEN + 10] ^= 0x80));
    assert_eq!(
        dev_b.sync_now().await.unwrap_err().code(),
        ErrorCode::CryptoFailed
    );
    assert_eq!(
        dev_b
            .cas
            .read_local_blob_bytes(&dev_b.store, &md_sha)
            .unwrap_err()
            .code(),
        ErrorCode::BlobMissing
    );

    // Restore remote blob and verify healing retry downloads verified bytes.
    assert!(mem.tamper_bytes(&blob_key, |b| b[e2ee::LBLOB1_HEADER_LEN + 10] ^= 0x80));
    let rep_b3 = dev_b.sync_now().await.expect("sync healed blob");
    assert_eq!(rep_b3.pulled_packs, 0);
    assert_eq!(rep_b3.downloaded_blobs, 1);
    assert_eq!(
        dev_b
            .cas
            .read_local_blob_bytes(&dev_b.store, &md_sha)
            .expect("read healed CAS blob"),
        md_bytes
    );
}

// ==================== 5. Write-Ahead Outbox Zero Nonce Reuse (Gate 1 C3) ====================

#[tokio::test]
async fn write_ahead_outbox_zero_nonce_reuse_across_retry_failures() {
    let mem = Arc::new(MemoryObjectStore::new());
    let fault = Arc::new(FaultInjectingStore::new(Arc::clone(&mem)));
    let backend: Arc<dyn ObjectStoreBackend> = fault.clone();

    let dev_a = TestDevice::new("outbox_dev_a", Arc::clone(&backend));
    let status_a = dev_a
        .configure("outbox-retry-ns", PASS_V1)
        .await
        .expect("configure dev_a");
    let (vault_id, keys) = dev_a.cached_vault_keys();
    let peer_a_id = decode_hex_array::<{ e2ee::PEER_ID_LEN }>(
        status_a.local_peer_id.as_deref().expect("peer_a id"),
    );
    let hmac_a = e2ee::compute_peer_hmac(&keys, &peer_a_id);

    // Commit first local event and inject 2 consecutive upload failures before remote write.
    dev_a
        .store
        .commit_events(
            EventActor::User,
            &[sample_ingest_command(
                "doc-outbox-1",
                "Outbox First",
                "sealed before outage",
            )],
        )
        .expect("commit doc-outbox-1");
    fault.fail_next_lpk_before_write(2);

    // Attempt #1 fails after persisting sealed_bytes into e2ee_outbox.
    let err1 = dev_a.sync_now().await.unwrap_err();
    assert_eq!(err1.code(), ErrorCode::FetchFailed);
    assert!(dev_a.status().last_error.is_some());

    let (outbox_seq, outbox_id_hex, outbox_uploaded, outbox_bytes): (i64, String, i64, Vec<u8>) =
        dev_a
            .store
            .with_connection(|conn| {
                conn.query_row(
                    "SELECT pack_seq, pack_id_hex, uploaded, sealed_bytes
                     FROM e2ee_outbox WHERE pack_seq = 1",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .map_err(Into::into)
            })
            .expect("read pending outbox row");
    assert_eq!(outbox_seq, 1);
    assert_eq!(outbox_uploaded, 0);
    assert!(!outbox_bytes.is_empty());

    let attempts_after_1 = fault.lpk_put_attempts();
    assert_eq!(attempts_after_1.len(), 1);
    assert!(attempts_after_1[0].0.contains(&outbox_id_hex));
    assert_eq!(attempts_after_1[0].1, outbox_bytes);

    // Commit a SECOND local event while pack 1 is still un-uploaded in e2ee_outbox!
    // Must NEVER re-seal pack 1 with different plaintext under the same pack_id/nonce.
    dev_a
        .store
        .commit_events(
            EventActor::User,
            &[sample_ingest_command(
                "doc-outbox-2",
                "Outbox Second",
                "created during outage",
            )],
        )
        .expect("commit doc-outbox-2");

    // Attempt #2 still fails, re-uploading the exact byte-for-byte identical pack 1.
    let err2 = dev_a.sync_now().await.unwrap_err();
    assert_eq!(err2.code(), ErrorCode::FetchFailed);

    let attempts_after_2 = fault.lpk_put_attempts();
    assert_eq!(attempts_after_2.len(), 2);
    assert_eq!(attempts_after_2[1].0, attempts_after_1[0].0);
    assert_eq!(
        attempts_after_2[1].1, attempts_after_1[0].1,
        "retry #1 must send byte-for-byte identical sealed_bytes from e2ee_outbox"
    );

    // Fault counter is now 0 -> sync #3 flushes pending pack 1 verbatim, then seals fresh pack 2.
    let rep_ok = dev_a.sync_now().await.expect("sync #3 succeeds");
    assert_eq!(rep_ok.pushed_packs, 2);
    assert_eq!(rep_ok.pushed_events, 1);
    assert!(dev_a.status().last_error.is_none());

    let attempts_after_3 = fault.lpk_put_attempts();
    assert_eq!(attempts_after_3.len(), 4);
    assert_eq!(attempts_after_3[2].0, attempts_after_1[0].0);
    assert_eq!(
        attempts_after_3[2].1, attempts_after_1[0].1,
        "final upload of pack 1 must match prior attempts byte-for-byte"
    );

    let hdr1 = e2ee::parse_lpk1_header(&attempts_after_3[2].1).expect("parse pack 1 header");
    let hdr2 = e2ee::parse_lpk1_header(&attempts_after_3[3].1).expect("parse pack 2 header");
    assert_eq!(hdr1.pack_seq, 1);
    assert_eq!(hdr2.pack_seq, 2);
    assert_ne!(
        hdr1.pack_id, hdr2.pack_id,
        "new pack 2 must mint a fresh CSPRNG pack_id (zero nonce reuse)"
    );

    // M4 Pillar 4: after head.json covers pack_seq <= 2, pack 1 is atomically transferred into
    // `e2ee_processed_packs` and pruned from `e2ee_outbox`, while highest anchor pack 2 remains
    // marked uploaded = 1 with `sealed_bytes` scrubbed to empty BLOB.
    let (rows, pruned_in_processed): (Vec<(i64, i64, i64)>, Option<String>) = dev_a
        .store
        .with_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT pack_seq, uploaded, LENGTH(sealed_bytes)
                 FROM e2ee_outbox ORDER BY pack_seq ASC",
            )?;
            let mapped = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            let rows = mapped.collect::<Result<Vec<_>, _>>()?;
            let pruned_pack_id: Option<String> = conn
                .query_row(
                    "SELECT pack_id_hex FROM e2ee_processed_packs
                     WHERE peer_hmac_hex = ?1 AND pack_seq = 1",
                    [&hmac_a],
                    |r| r.get(0),
                )
                .ok();
            Ok((rows, pruned_pack_id))
        })
        .expect("inspect uploaded outbox rows and pruned processed_packs transfer");
    assert_eq!(rows, [(2, 1, 0)]);
    assert_eq!(
        pruned_in_processed.as_deref(),
        Some(hex::encode(hdr1.pack_id).as_str())
    );

    // Sub-case B: server persisted pack 3 before HTTP response timed out -> retry gets Ok(false)
    // from put_object_if_absent and completes idempotently with identical bytes.
    dev_a
        .store
        .commit_events(
            EventActor::User,
            &[sample_ingest_command(
                "doc-outbox-3",
                "Outbox Timeout After Write",
                "already written remotely",
            )],
        )
        .expect("commit doc-outbox-3");
    fault.fail_next_lpk_after_write(1);
    let err3 = dev_a.sync_now().await.unwrap_err();
    assert_eq!(err3.code(), ErrorCode::FetchFailed);

    fault.clear_faults();
    let rep_idempotent = dev_a
        .sync_now()
        .await
        .expect("retry after post-write timeout succeeds idempotently");
    assert_eq!(rep_idempotent.pushed_packs, 1);

    let all_attempts = fault.lpk_put_attempts();
    assert_eq!(all_attempts.len(), 6);
    assert_eq!(all_attempts[4].0, all_attempts[5].0);
    assert_eq!(all_attempts[4].1, all_attempts[5].1);

    let hdr3 = e2ee::parse_lpk1_header(&all_attempts[5].1).expect("parse pack 3 header");
    assert_eq!(hdr3.pack_seq, 3);
    assert_ne!(hdr3.pack_id, hdr1.pack_id);
    assert_ne!(hdr3.pack_id, hdr2.pack_id);

    // Open all 3 stored remote packs and verify distinct single-event payloads.
    for (seq, pack_id, expected_doc) in [
        (1u64, hdr1.pack_id, "doc-outbox-1"),
        (2u64, hdr2.pack_id, "doc-outbox-2"),
        (3u64, hdr3.pack_id, "doc-outbox-3"),
    ] {
        let filename = e2ee::format_pack_filename(seq, &pack_id);
        let key = e2ee::format_pack_object_key(&hmac_a, seq, &pack_id);
        let wire = mem
            .get_object(&key)
            .await
            .expect("get remote pack")
            .expect("remote pack exists");
        let opened = e2ee::open_lpk1_pack(&keys, &vault_id, 1, &hmac_a, &filename, &wire)
            .expect("open remote pack");
        assert_eq!(opened.payload.events.len(), 1);
        match &opened.payload.events[0].command {
            DomainCommand::IngestDocument { id, .. } => assert_eq!(id, expected_doc),
            other => panic!("unexpected command in pack {seq}: {other:?}"),
        }
    }
}

// ==================== 6. Dual-Device Convergence, Dedup & Rotation ====================

#[tokio::test]
async fn dual_device_convergence_blob_dedup_rotation_and_rollback_defense() {
    let mem = Arc::new(MemoryObjectStore::new());
    let recorder = Arc::new(FaultInjectingStore::new(Arc::clone(&mem)));
    let backend: Arc<dyn ObjectStoreBackend> = recorder.clone();
    let ns = "dual-device-convergence-ns";

    let dev_a = TestDevice::new("conv_dev_a", Arc::clone(&backend));
    let dev_b = TestDevice::new("conv_dev_b", Arc::clone(&backend));

    // Device A initializes vault at wrap_generation = 1.
    let status_a = dev_a.configure(ns, PASS_V1).await.expect("configure dev_a");
    assert!(status_a.enabled);
    assert!(status_a.initialized);
    assert!(status_a.unlocked);
    assert_eq!(status_a.wrap_generation, 1);
    assert!(dev_a.vault.is_encrypted_v2().expect("SecretVault v2 check"));
    let vault_v1_bytes = mem
        .get_object(&e2ee::format_versioned_vault_key(1))
        .await
        .expect("read vault.1.json")
        .expect("vault.1.json created");
    assert_eq!(
        mem.get_object("vault.json")
            .await
            .expect("read vault.json")
            .expect("vault.json exists"),
        vault_v1_bytes
    );

    let (_, keys) = dev_a.cached_vault_keys();

    // Device A imports a multi-chapter EPUB book + a shared Markdown file (for CAS dedup test).
    let epub_bytes = build_multi_chapter_epub();
    let epub_res = import_library_file(
        &dev_a.store,
        &dev_a.cas,
        &ImportLibraryFileRequest {
            filename: "ciphercraft.epub".to_owned(),
            mime: Some("application/epub+zip".to_owned()),
            data_base64: Some(STANDARD.encode(&epub_bytes)),
            blob_sha256: None,
            title_override: None,
            author_override: None,
            folder: Some("Cryptography".to_owned()),
        },
    )
    .expect("import multi-chapter EPUB on dev_a");
    assert_eq!(epub_res.meta.format, LibraryFormat::Epub);
    assert_eq!(epub_res.chapters_count, 3);
    assert_eq!(epub_res.meta.linear_chapters, 2);
    let epub_doc_id = epub_res.document.id.clone();
    let epub_sha = epub_res.blob_sha256.expect("EPUB CAS sha256");
    let epub_sha_raw = decode_hex_array::<{ e2ee::SHA256_LEN }>(&epub_sha);
    assert_eq!(hex::encode(Sha256::digest(&epub_bytes)), epub_sha);

    let shared_md_bytes: &[u8] =
        b"# Shared Reference SentinelSharedGuide55\n\nContent-addressed blobs deduplicate cleanly.";
    let shared_res_a = import_library_file(
        &dev_a.store,
        &dev_a.cas,
        &ImportLibraryFileRequest {
            filename: "shared-guide.md".to_owned(),
            mime: Some("text/markdown".to_owned()),
            data_base64: Some(STANDARD.encode(shared_md_bytes)),
            blob_sha256: None,
            title_override: None,
            author_override: None,
            folder: None,
        },
    )
    .expect("import shared markdown on dev_a");
    let shared_sha = shared_res_a.blob_sha256.expect("shared blob sha256");
    let shared_sha_raw = decode_hex_array::<{ e2ee::SHA256_LEN }>(&shared_sha);
    let shared_blob_key =
        e2ee::format_blob_object_key(&e2ee::blob_path_hmac_hex(&keys, &shared_sha_raw));

    // Device A adds an annotation on EPUB chapter 0 + two FSRS vocab cards.
    let sesq_cmd_a = build_upsert_vocab_command(&UpsertVocabCardInput {
        word: "Sesquipedalian",
        lang: "en",
        phonetic: Some("/ˌsɛskwɪpɪˈdeɪliən/"),
        definition: "SentinelDefWordOne characterized by long words.",
        translation: Some("冗长用词的"),
        document_id: Some(&epub_doc_id),
        chapter_index: 0,
        block_index: 0,
        sentence_index: 0,
        context_sentence: "A sesquipedalian treatise on zero-knowledge proofs.",
        source_title: Some("Ciphercraft Odyssey SentinelTitle99"),
        now_ms: 1_740_000_000_000,
    });
    let persp_cmd_a = build_upsert_vocab_command(&UpsertVocabCardInput {
        word: "perspicacious",
        lang: "en",
        phonetic: None,
        definition: "SentinelDefWordTwo having ready insight into things.",
        translation: None,
        document_id: Some(&epub_doc_id),
        chapter_index: 1,
        block_index: 0,
        sentence_index: 0,
        context_sentence: "The perspicacious auditor caught the downgrade.",
        source_title: Some("Ciphercraft Odyssey SentinelTitle99"),
        now_ms: 1_740_000_000_000,
    });
    dev_a
        .store
        .commit_events(
            EventActor::User,
            &[
                DomainCommand::SaveAnnotation {
                    id: "ann-epub-ch0".to_owned(),
                    document_id: epub_doc_id.clone(),
                    chapter_index: 0,
                    start_block: 0,
                    start_sentence: 0,
                    end_block: 0,
                    end_sentence: 0,
                    quote_text: "SentinelCh1BodyAlpha explores authenticated framing.".to_owned(),
                    note_text: "SentinelSecretNote42".to_owned(),
                    color: "amber".to_owned(),
                    revision_id: None,
                },
                sesq_cmd_a,
                persp_cmd_a,
            ],
        )
        .expect("commit annotation and vocab cards on dev_a");

    let rep_a1 = dev_a.sync_now().await.expect("dev_a initial sync");
    assert!(rep_a1.pushed_packs >= 1);
    assert_eq!(rep_a1.uploaded_blobs, 2);
    assert_eq!(rep_a1.pulled_packs, 0);
    assert_eq!(rep_a1.downloaded_blobs, 0);
    assert_eq!(rep_a1.wrap_generation, 1);

    // Untrusted server zero-knowledge scan before Device B joins.
    assert_remote_store_zero_knowledge(
        &mem,
        &[
            "Ciphercraft Odyssey",
            "SentinelTitle99",
            "SentinelCh1BodyAlpha",
            "SentinelCh2BodyBeta",
            "SentinelFootnoteGamma",
            "SentinelSecretNote42",
            "sesquipedalian",
            "perspicacious",
            "SentinelDefWordOne",
            "SentinelDefWordTwo",
            "SentinelSharedGuide55",
            "Ada Lovelace",
            "Cryptography",
            "ciphercraft.epub",
            PASS_V1,
            &epub_sha,
            &shared_sha,
        ],
        &[&epub_sha_raw, &shared_sha_raw],
    )
    .await;

    // Device B joins the same vault with passphrase, verifies lock/unlock guard.
    let status_b = dev_b.configure(ns, PASS_V1).await.expect("configure dev_b");
    assert_eq!(status_b.vault_id, status_a.vault_id);
    assert_ne!(status_b.local_peer_id, status_a.local_peer_id);
    assert!(status_b.unlocked);

    let locked_b = dev_b
        .coord
        .lock(&dev_b.store, &dev_b.vault)
        .expect("lock dev_b");
    assert!(!locked_b.unlocked);
    assert_eq!(
        dev_b.sync_now().await.unwrap_err().code(),
        ErrorCode::CryptoFailed
    );
    assert_eq!(
        dev_b
            .unlock("wrong-unlock-passphrase")
            .await
            .unwrap_err()
            .code(),
        ErrorCode::CryptoFailed
    );
    let unlocked_b = dev_b.unlock(PASS_V1).await.expect("unlock dev_b");
    assert!(unlocked_b.unlocked);

    // Offline work on Device B (before syncing with Device A):
    // 1. Import identical shared_guide.md bytes (tests ciphertext dedup via head_object).
    let shared_res_b = import_library_file(
        &dev_b.store,
        &dev_b.cas,
        &ImportLibraryFileRequest {
            filename: "shared-guide.md".to_owned(),
            mime: Some("text/markdown".to_owned()),
            data_base64: Some(STANDARD.encode(shared_md_bytes)),
            blob_sha256: None,
            title_override: None,
            author_override: None,
            folder: None,
        },
    )
    .expect("import shared markdown on dev_b");
    assert_eq!(
        shared_res_b.blob_sha256.as_deref(),
        Some(shared_sha.as_str())
    );

    // 2. Import a distinct Markdown document.
    let field_md_bytes: &[u8] = concat!(
        "# Obsidian Notes SentinelMdTitle77\n\n",
        "First section notes.\n\n",
        "## Lattice Notes\n\n",
        "Second section body SentinelMdBody88.",
    )
    .as_bytes();
    let field_res_b = import_library_file(
        &dev_b.store,
        &dev_b.cas,
        &ImportLibraryFileRequest {
            filename: "field-notes.md".to_owned(),
            mime: Some("text/markdown".to_owned()),
            data_base64: Some(STANDARD.encode(field_md_bytes)),
            blob_sha256: None,
            title_override: None,
            author_override: None,
            folder: None,
        },
    )
    .expect("import field-notes markdown on dev_b");
    let field_sha = field_res_b.blob_sha256.expect("field blob sha256");
    let field_sha_raw = decode_hex_array::<{ e2ee::SHA256_LEN }>(&field_sha);

    // 3. Add a new vocab card AND upsert + review "sesquipedalian" offline (Gate 1 H12 same ID).
    let sesq_card_id = deterministic_vocab_card_id("sesquipedalian", "en");
    let sesq_cmd_b = build_upsert_vocab_command(&UpsertVocabCardInput {
        word: "sesquipedalian",
        lang: "en",
        phonetic: Some("/ˌsɛskwɪpɪˈdeɪliən/"),
        definition: "SentinelDefWordOne characterized by long words.",
        translation: Some("冗长用词的"),
        document_id: Some(&field_res_b.document.id),
        chapter_index: 0,
        block_index: 0,
        sentence_index: 0,
        context_sentence: "Offline note mentioning a sesquipedalian sentence.",
        source_title: Some("Obsidian Notes SentinelMdTitle77"),
        now_ms: 1_740_000_010_000,
    });
    let ephem_cmd_b = build_upsert_vocab_command(&UpsertVocabCardInput {
        word: "ephemeral",
        lang: "en",
        phonetic: None,
        definition: "SentinelDefWordThree lasting for a very short time.",
        translation: None,
        document_id: Some(&field_res_b.document.id),
        chapter_index: 0,
        block_index: 0,
        sentence_index: 0,
        context_sentence: "Ephemeral session keys are zeroized promptly.",
        source_title: Some("Obsidian Notes SentinelMdTitle77"),
        now_ms: 1_740_000_010_000,
    });
    dev_b
        .store
        .commit_events(EventActor::User, &[sesq_cmd_b, ephem_cmd_b])
        .expect("commit offline vocab cards on dev_b");
    let review_resp = commit_vocab_review(
        &dev_b.store,
        &ReviewVocabCardRequest {
            card_id: sesq_card_id.clone(),
            rating: VocabReviewRating::Good,
            now_ms: Some(1_740_000_060_000),
        },
    )
    .expect("commit offline FSRS review on dev_b");
    assert_eq!(review_resp.card.fsrs.reps, 1);
    assert_eq!(review_resp.card.fsrs.state, VocabCardState::Review);

    // Device B syncs: deduplicates shared-guide.md via head_object, uploads only field-notes.md,
    // pulls Device A's packs, and downloads + decrypts Device A's EPUB CAS blob automatically!
    let rep_b1 = dev_b.sync_now().await.expect("dev_b first sync");
    assert!(rep_b1.pushed_packs >= 1);
    assert_eq!(
        rep_b1.uploaded_blobs, 1,
        "shared-guide.md must be deduplicated via head_object"
    );
    assert_eq!(
        recorder.count_put_if_absent_for_key(&shared_blob_key),
        1,
        "shared CAS blob must only be uploaded once across both devices"
    );
    assert!(rep_b1.pulled_packs >= 1);
    assert_eq!(rep_b1.downloaded_blobs, 1);

    // Device A syncs to pull Device B's markdown document, vocab cards, FSRS review, and blob.
    let rep_a2 = dev_a.sync_now().await.expect("dev_a second sync");
    assert_eq!(rep_a2.pushed_packs, 0);
    assert_eq!(rep_a2.uploaded_blobs, 0);
    assert!(rep_a2.pulled_packs >= 1);
    assert_eq!(rep_a2.downloaded_blobs, 1);

    // Re-verify zero-knowledge property across all remote objects including Device B's data.
    assert_remote_store_zero_knowledge(
        &mem,
        &[
            "SentinelMdTitle77",
            "SentinelMdBody88",
            "SentinelDefWordThree",
            "ephemeral",
            "field-notes.md",
            &field_sha,
        ],
        &[&field_sha_raw],
    )
    .await;

    // Verify full state convergence between Device A and Device B.
    assert_devices_converged(&dev_a, &dev_b);

    let cards_a = list_vocab_cards(&dev_a.store, None).expect("list cards on dev_a");
    assert_eq!(
        cards_a.len(),
        3,
        "deterministic vocab ID prevented duplication"
    );
    let sesq_a = cards_a
        .iter()
        .find(|c| c.id == sesq_card_id)
        .expect("sesquipedalian card present");
    assert_eq!(sesq_a.fsrs.reps, 1);
    assert_eq!(sesq_a.fsrs.state, VocabCardState::Review);
    assert_eq!(sesq_a.fsrs, review_resp.card.fsrs);

    let stats_a = get_vocab_stats(&dev_a.store, 1_750_000_000_000).expect("stats dev_a");
    assert_eq!(stats_a.total_cards, 3);
    assert_eq!(stats_a.total_reviews, 1);
    assert_eq!(stats_a.review_count, 1);
    assert_eq!(stats_a.new_count, 2);

    // Verify local CAS blobs exist and match plaintext byte-for-byte on both devices.
    assert_eq!(
        dev_b
            .cas
            .read_local_blob_bytes(&dev_b.store, &epub_sha)
            .expect("dev_b decrypted EPUB blob"),
        epub_bytes
    );
    assert_eq!(
        dev_a
            .cas
            .read_local_blob_bytes(&dev_a.store, &field_sha)
            .expect("dev_a decrypted markdown blob"),
        field_md_bytes
    );

    // Verify rebuild_projections() on Device B preserves exact convergence (Invariant 2).
    let _ = dev_b
        .store
        .rebuild_projections()
        .expect("rebuild projections on dev_b");
    assert_devices_converged(&dev_a, &dev_b);

    // Echo suppression (Gate 1 M12): idle sync on both devices pushes 0 packs.
    let idle_a = dev_a.sync_now().await.expect("dev_a idle sync");
    assert_eq!(idle_a.pushed_packs, 0);
    assert_eq!(idle_a.pushed_events, 0);
    assert_eq!(idle_a.pulled_packs, 0);
    assert_eq!(idle_a.uploaded_blobs, 0);
    assert_eq!(idle_a.downloaded_blobs, 0);

    let idle_b = dev_b.sync_now().await.expect("dev_b idle sync");
    assert_eq!(idle_b.pushed_packs, 0);
    assert_eq!(idle_b.pushed_events, 0);
    assert_eq!(idle_b.pulled_packs, 0);
    assert_eq!(idle_b.uploaded_blobs, 0);
    assert_eq!(idle_b.downloaded_blobs, 0);

    // Committing 1 new local event on Device A pushes strictly that 1 event (no echo piggybacking).
    dev_a
        .store
        .commit_events(
            EventActor::User,
            &[DomainCommand::SaveAnnotation {
                id: "ann-no-echo".to_owned(),
                document_id: epub_doc_id.clone(),
                chapter_index: 1,
                start_block: 0,
                start_sentence: 0,
                end_block: 0,
                end_sentence: 0,
                quote_text: concat!(
                    "SentinelCh2BodyBeta explains opaque content addressing ",
                    "and deterministic replay.",
                )
                .to_owned(),
                note_text: "Single non-echo event".to_owned(),
                color: "mint".to_owned(),
                revision_id: None,
            }],
        )
        .expect("commit single local annotation");
    let rep_no_echo = dev_a.sync_now().await.expect("sync single local event");
    assert_eq!(rep_no_echo.pushed_packs, 1);
    assert_eq!(rep_no_echo.pushed_events, 1);

    let rep_b_pull = dev_b.sync_now().await.expect("dev_b pulls single event");
    assert_eq!(rep_b_pull.pushed_packs, 0);
    assert_eq!(rep_b_pull.pulled_packs, 1);
    assert_eq!(rep_b_pull.pulled_events_accepted, 1);

    // Passphrase rotation (Gate 1 M4): generation 1 -> 2.
    assert_eq!(
        dev_a.rotate(PASS_V1, PASS_V1).await.unwrap_err().code(),
        ErrorCode::ValidationFailed
    );
    assert_eq!(
        dev_a
            .rotate("wrong-old-passphrase", PASS_V2)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::CryptoFailed
    );

    let rot_status = dev_a
        .rotate(PASS_V1, PASS_V2)
        .await
        .expect("rotate passphrase 1 -> 2");
    assert_eq!(rot_status.wrap_generation, 2);
    assert!(rot_status.unlocked);

    let vault_v2_bytes = mem
        .get_object(&e2ee::format_versioned_vault_key(2))
        .await
        .expect("read vault.2.json")
        .expect("vault.2.json written");
    assert_eq!(
        mem.get_object("vault.json")
            .await
            .expect("read updated vault.json")
            .expect("vault.json exists"),
        vault_v2_bytes
    );
    assert_eq!(
        mem.get_object(&e2ee::format_versioned_vault_key(1))
            .await
            .expect("read preserved vault.1.json")
            .expect("vault.1.json preserved"),
        vault_v1_bytes
    );

    // Concurrent passphrase rotation guard (pre-existing vault.3.json -> ErrorCode::Conflict).
    mem.put_object(
        &e2ee::format_versioned_vault_key(3),
        b"{}".to_vec(),
        "application/json",
    )
    .await
    .expect("plant competing vault.3.json");
    assert_eq!(
        dev_a.rotate(PASS_V2, PASS_V3).await.unwrap_err().code(),
        ErrorCode::Conflict
    );
    assert_eq!(dev_a.status().wrap_generation, 2);
    assert!(mem.delete_object(&e2ee::format_versioned_vault_key(3)));

    // Write a new generation-2 event on Device A and pull on Device B (bumping B's pin to 2).
    dev_a
        .store
        .commit_events(
            EventActor::User,
            &[DomainCommand::SaveAnnotation {
                id: "ann-gen2".to_owned(),
                document_id: epub_doc_id,
                chapter_index: 2,
                start_block: 0,
                start_sentence: 0,
                end_block: 0,
                end_sentence: 0,
                quote_text: "SentinelFootnoteGamma records proof details.".to_owned(),
                note_text: "Sealed at wrap generation 2".to_owned(),
                color: "sky".to_owned(),
                revision_id: None,
            }],
        )
        .expect("commit gen-2 annotation");
    let rep_a_gen2 = dev_a.sync_now().await.expect("sync gen-2 pack");
    assert_eq!(rep_a_gen2.wrap_generation, 2);
    assert_eq!(rep_a_gen2.pushed_packs, 1);

    let rep_b_gen2 = dev_b.sync_now().await.expect("dev_b sync gen-2 pack");
    assert_eq!(rep_b_gen2.wrap_generation, 2);
    assert_eq!(rep_b_gen2.pulled_packs, 1);
    assert_eq!(dev_b.status().wrap_generation, 2);

    // Brand-new Device C joining at generation 2 rejects PASS_V1, accepts PASS_V2, and decrypts
    // all historical generation-1 packs & CAS blobs plus the generation-2 pack (Gate 1 M1).
    let dev_c = TestDevice::new("conv_dev_c", Arc::clone(&backend));
    assert_eq!(
        dev_c.configure(ns, PASS_V1).await.unwrap_err().code(),
        ErrorCode::CryptoFailed
    );
    let status_c = dev_c
        .configure(ns, PASS_V2)
        .await
        .expect("dev_c join at gen 2");
    assert_eq!(status_c.vault_id, status_a.vault_id);
    assert_eq!(status_c.wrap_generation, 2);
    let rep_c = dev_c
        .sync_now()
        .await
        .expect("dev_c decrypt historical gen-1 & gen-2 packs and blobs");
    assert!(rep_c.pulled_packs >= 3);
    assert_eq!(rep_c.downloaded_blobs, 3);
    assert_eq!(
        dev_c
            .cas
            .read_local_blob_bytes(&dev_c.store, &epub_sha)
            .expect("dev_c decrypted historical gen-1 EPUB blob"),
        epub_bytes
    );
    assert_devices_converged(&dev_a, &dev_c);

    // Rollback attack: replace remote vault.json with authentic older vault.1.json!
    mem.put_object("vault.json", vault_v1_bytes, "application/json")
        .await
        .expect("roll back vault.json to gen 1");
    assert_eq!(
        dev_a.sync_now().await.unwrap_err().code(),
        ErrorCode::CryptoFailed,
        "dev_a monotonic min_wrap_generation must reject rollback to vault.1.json"
    );
    assert_eq!(
        dev_b.sync_now().await.unwrap_err().code(),
        ErrorCode::CryptoFailed,
        "dev_b monotonic min_wrap_generation must reject rollback to vault.1.json"
    );
    assert_eq!(
        dev_c.sync_now().await.unwrap_err().code(),
        ErrorCode::CryptoFailed,
        "dev_c monotonic min_wrap_generation must reject rollback to vault.1.json"
    );
    let _ = dev_a
        .coord
        .lock(&dev_a.store, &dev_a.vault)
        .expect("lock dev_a");
    assert_eq!(
        dev_a.unlock(PASS_V1).await.unwrap_err().code(),
        ErrorCode::CryptoFailed,
        "unlock must reject rolled-back vault.1.json pre-KDF"
    );

    // Restoring vault.2.json recovers cleanly under PASS_V2.
    mem.put_object("vault.json", vault_v2_bytes, "application/json")
        .await
        .expect("restore vault.2.json");
    let recovered = dev_a
        .unlock(PASS_V2)
        .await
        .expect("unlock dev_a with PASS_V2");
    assert!(recovered.unlocked);
    assert_eq!(recovered.wrap_generation, 2);
    let rep_recovered = dev_a.sync_now().await.expect("sync after rollback healed");
    assert_eq!(rep_recovered.pushed_packs, 0);
    assert_eq!(rep_recovered.pulled_packs, 0);
    assert_eq!(rep_recovered.wrap_generation, 2);
}

// ==================== 7. Forked Peer & Backup-Restore Resilience (Gate 1 H5) ====================

#[tokio::test]
async fn forked_peer_store_epoch_rotation_and_same_seq_distinct_pack_ids() {
    let mem = Arc::new(MemoryObjectStore::new());
    let backend: Arc<dyn ObjectStoreBackend> = mem.clone();
    let ns = "fork-resilience-ns";

    let dev_a = TestDevice::new("fork_dev_a", Arc::clone(&backend));
    let dev_b = TestDevice::new("fork_dev_b", Arc::clone(&backend));

    let status_a1 = dev_a.configure(ns, PASS_V1).await.expect("configure dev_a");
    let _ = dev_b.configure(ns, PASS_V1).await.expect("configure dev_b");

    let (_, keys) = dev_a.cached_vault_keys();
    let peer_hex_before = status_a1
        .local_peer_id
        .expect("initial local_peer_id present");
    let peer_id_before = decode_hex_array::<{ e2ee::PEER_ID_LEN }>(&peer_hex_before);
    let peer_hmac_before = e2ee::compute_peer_hmac(&keys, &peer_id_before);

    // Part A: Push under initial store_epoch, sync to Device B.
    dev_a
        .store
        .commit_events(
            EventActor::User,
            &[sample_ingest_command(
                "doc-epoch-1",
                "Epoch One",
                "before restore",
            )],
        )
        .expect("commit doc-epoch-1");
    let rep_a1 = dev_a.sync_now().await.expect("sync epoch 1");
    assert_eq!(rep_a1.pushed_packs, 1);
    let before_packs = mem
        .list_prefix(&format!("peers/{peer_hmac_before}/packs/"))
        .await
        .expect("list packs before rotation");
    assert_eq!(before_packs.len(), 1);

    let rep_b1 = dev_b.sync_now().await.expect("dev_b pull epoch 1");
    assert_eq!(rep_b1.pulled_packs, 1);
    assert!(dev_b
        .store
        .get_document("doc-epoch-1")
        .expect("get doc-epoch-1")
        .is_some());

    // Simulate restoring Device A from a backup snapshot with a new store_epoch AND a stale
    // corrupted un-uploaded outbox row from the previous epoch (must be wiped on rotation!).
    dev_a
        .store
        .with_immediate_tx(|tx| {
            tx.execute(
                "UPDATE schema_meta SET value = 'epoch-restored-snapshot-v2'
                 WHERE key = 'store_epoch'",
                [],
            )?;
            tx.execute(
                "INSERT INTO e2ee_outbox (
                    pack_seq, pack_id_hex, min_local_seq, max_local_seq,
                    sealed_bytes, uploaded, created_at
                 ) VALUES (99, ?1, 1, 1, X'deadbeef', 0, 1740000000000)",
                params!["0".repeat(32)],
            )?;
            Ok(())
        })
        .expect("simulate backup restore epoch change");

    dev_a
        .store
        .commit_events(
            EventActor::User,
            &[sample_ingest_command(
                "doc-epoch-2",
                "Epoch Two",
                "after restore",
            )],
        )
        .expect("commit doc-epoch-2");

    // sync_now detects store_epoch drift, rotates local_peer_id, clears stale outbox, and pushes
    // under a brand-new peer_hmac directory without colliding with prior peer_hmac pack_seq=1.
    let rep_a2 = dev_a
        .sync_now()
        .await
        .expect("sync after store_epoch change succeeds");
    assert!(rep_a2.pushed_packs >= 1);

    let peer_hex_after = dev_a
        .status()
        .local_peer_id
        .expect("rotated local_peer_id present");
    assert_ne!(
        peer_hex_after, peer_hex_before,
        "local_peer_id must rotate automatically when store_epoch changes"
    );
    let stored_epoch: Option<String> = dev_a
        .store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT store_epoch FROM e2ee_config WHERE singleton_id = 1",
                [],
                |r| r.get(0),
            )
            .map_err(Into::into)
        })
        .expect("read stored e2ee_config.store_epoch");
    assert_eq!(stored_epoch.as_deref(), Some("epoch-restored-snapshot-v2"));

    let stale_outbox_count: i64 = dev_a
        .store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM e2ee_outbox WHERE pack_seq = 99",
                [],
                |r| r.get(0),
            )
            .map_err(Into::into)
        })
        .expect("check stale outbox cleared");
    assert_eq!(stale_outbox_count, 0);

    let peer_id_after = decode_hex_array::<{ e2ee::PEER_ID_LEN }>(&peer_hex_after);
    let peer_hmac_after = e2ee::compute_peer_hmac(&keys, &peer_id_after);
    assert_ne!(peer_hmac_after, peer_hmac_before);

    let old_dir_packs = mem
        .list_prefix(&format!("peers/{peer_hmac_before}/packs/"))
        .await
        .expect("list original peer packs");
    assert_eq!(old_dir_packs.len(), 1);
    let new_dir_packs = mem
        .list_prefix(&format!("peers/{peer_hmac_after}/packs/0000000000000001_"))
        .await
        .expect("list rotated peer packs");
    assert_eq!(new_dir_packs.len(), 1);

    let rep_b2 = dev_b.sync_now().await.expect("dev_b pull rotated peer");
    assert_eq!(rep_b2.pulled_packs, 1);
    assert_eq!(rep_b2.pulled_events_accepted, 1);
    assert!(dev_b
        .store
        .get_document("doc-epoch-1")
        .expect("doc-epoch-1 retained")
        .is_some());
    assert!(dev_b
        .store
        .get_document("doc-epoch-2")
        .expect("doc-epoch-2 received")
        .is_some());

    // Part B: Two forked snapshots sharing the exact same (peer_id, pack_seq = 1) with distinct
    // CSPRNG pack_ids are BOTH processed via (peer_hmac_hex, pack_seq, pack_id_hex).
    let forked_peer_id = [0xF4u8; e2ee::PEER_ID_LEN];
    let forked_peer_hmac = e2ee::compute_peer_hmac(&keys, &forked_peer_id);

    let payload_alpha = E2eePackPayload {
        events: vec![sample_event(
            1,
            "ev-fork-alpha",
            "doc-fork-alpha",
            "fork branch alpha",
        )],
        raw_commands: BTreeMap::new(),
    };
    let payload_beta = E2eePackPayload {
        events: vec![sample_event(
            1,
            "ev-fork-beta",
            "doc-fork-beta",
            "fork branch beta",
        )],
        raw_commands: BTreeMap::new(),
    };
    let pack_alpha =
        e2ee::seal_lpk1_pack(&keys, &forked_peer_id, 1, 1, &payload_alpha).expect("seal alpha");
    let pack_beta =
        e2ee::seal_lpk1_pack(&keys, &forked_peer_id, 1, 1, &payload_beta).expect("seal beta");
    assert_ne!(pack_alpha.pack_id, pack_beta.pack_id);

    let key_alpha = e2ee::format_pack_object_key(&forked_peer_hmac, 1, &pack_alpha.pack_id);
    let key_beta = e2ee::format_pack_object_key(&forked_peer_hmac, 1, &pack_beta.pack_id);
    let head_alpha = e2ee::build_peer_head_manifest(
        &keys,
        &forked_peer_id,
        1,
        &pack_alpha.pack_id,
        1_740_000_000_500,
    );

    mem.put_object(&key_alpha, pack_alpha.bytes, "application/octet-stream")
        .await
        .expect("upload fork pack alpha");
    mem.put_object(
        &e2ee::format_peer_head_key(&forked_peer_hmac),
        serde_json::to_vec(&head_alpha).expect("serialize head alpha"),
        "application/json",
    )
    .await
    .expect("upload head alpha");

    let rep_fork_1 = dev_b.sync_now().await.expect("pull first fork pack");
    assert_eq!(rep_fork_1.pulled_packs, 1);
    assert!(dev_b
        .store
        .get_document("doc-fork-alpha")
        .expect("get alpha")
        .is_some());
    assert!(dev_b
        .store
        .get_document("doc-fork-beta")
        .expect("get beta before upload")
        .is_none());

    // Upload sibling fork sharing pack_seq = 1 while leaving head.json pointed at alpha.
    mem.put_object(&key_beta, pack_beta.bytes, "application/octet-stream")
        .await
        .expect("upload fork pack beta");

    let rep_fork_2 = dev_b.sync_now().await.expect("pull sibling fork pack");
    assert_eq!(rep_fork_2.pulled_packs, 1);
    assert_eq!(rep_fork_2.pulled_events_accepted, 1);
    assert!(dev_b
        .store
        .get_document("doc-fork-alpha")
        .expect("alpha still present")
        .is_some());
    assert!(dev_b
        .store
        .get_document("doc-fork-beta")
        .expect("beta applied despite shared pack_seq")
        .is_some());

    // Verify e2ee_processed_packs tracks both distinct (peer_hmac_hex, pack_seq, pack_id_hex) keys.
    let mut recorded_ids: Vec<String> = dev_b
        .store
        .with_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT pack_id_hex FROM e2ee_processed_packs
                 WHERE peer_hmac_hex = ?1 AND pack_seq = 1
                 ORDER BY pack_id_hex ASC",
            )?;
            let mapped = stmt.query_map(params![forked_peer_hmac], |r| r.get(0))?;
            mapped.collect::<Result<Vec<_>, _>>().map_err(Into::into)
        })
        .expect("query processed packs for forked peer");
    let mut expected_ids = [pack_alpha.pack_id_hex, pack_beta.pack_id_hex];
    expected_ids.sort();
    recorded_ids.sort();
    assert_eq!(recorded_ids, expected_ids);

    // Subsequent sync re-processes neither pack.
    let rep_fork_idle = dev_b.sync_now().await.expect("idle after both forks");
    assert_eq!(rep_fork_idle.pulled_packs, 0);
    assert_eq!(rep_fork_idle.pushed_packs, 0);
}

#[tokio::test]
async fn sqlite_backup_restore_recovers_own_remote_packs_and_enforces_gate2_guards() {
    use lumi_core::object_store::MAX_MEMORY_NAMESPACE_BYTES;
    use std::sync::atomic::{AtomicUsize, Ordering};

    // 1. Gate 2 H-A: Non-override coordinator forbids Memory backend when allow_private is false.
    let prod_coord = E2eeSyncCoordinator::new(SsrfGuard::default());
    let guard_dir = TempDir::new().expect("guard temp dir");
    let guard_store =
        Arc::new(UserStore::open_empty(guard_dir.path().join("lumi.sqlite")).expect("open store"));
    let guard_vault = Arc::new(SecretVault::new(guard_dir.path().join("secrets.json")));
    let forbidden_mem = prod_coord
        .configure(
            Arc::clone(&guard_store),
            Arc::clone(&guard_vault),
            ConfigureE2eeRequest {
                enabled: true,
                backend: E2eeBackendKind::Memory,
                endpoint_url: "memory://shared".to_owned(),
                bucket_or_root: "tenant-probe".to_owned(),
                region: None,
                access_key_or_user: None,
                secret_key_or_password: None,
                passphrase: Some(PASS_V1.to_owned()),
                allow_private_endpoint: false,
            },
            false,
            None,
        )
        .await
        .expect_err("non-admin server tenant must not select Memory backend");
    assert_eq!(forbidden_mem.code(), ErrorCode::Forbidden);

    // 2. Gate 2 H-A: MemoryObjectStore enforces 64 MiB per-namespace quota.
    let quota_store = MemoryObjectStore::new();
    let half = vec![0x42u8; (MAX_MEMORY_NAMESPACE_BYTES / 2) + 1024];
    quota_store
        .put_object(
            "blobs/chunk_a.lblob",
            half.clone(),
            "application/octet-stream",
        )
        .await
        .expect("first 32 MiB+ object fits");
    let quota_err = quota_store
        .put_object_if_absent("blobs/chunk_b.lblob", half, "application/octet-stream")
        .await
        .expect_err("exceeding 64 MiB namespace quota must fail");
    assert_eq!(quota_err.code(), ErrorCode::QuotaExceeded);

    // 3. Gate 2 M-A: File-level SQLite backup restore recovers own post-backup remote packs
    //    and advances pack_seq monotonically without colliding with remote packs.
    let mem = Arc::new(MemoryObjectStore::new());
    let backend: Arc<dyn ObjectStoreBackend> = mem.clone();
    let dev_a = TestDevice::new("dev_backup_a", Arc::clone(&backend));
    let dev_b = TestDevice::new("dev_backup_b", Arc::clone(&backend));

    dev_a
        .configure("gate2-backup-restore", PASS_V1)
        .await
        .expect("configure dev_a");
    dev_b
        .configure("gate2-backup-restore", PASS_V1)
        .await
        .expect("configure dev_b");

    dev_a
        .store
        .commit_events(
            EventActor::User,
            &[sample_ingest_command("doc-bkp-1", "Pre-Backup 1", "alpha")],
        )
        .expect("commit doc-bkp-1");
    let rep_pre = dev_a.sync_now().await.expect("sync pre-backup pack 1");
    assert_eq!(rep_pre.pushed_packs, 1);

    // Snapshot a file-level SQLite backup containing identical store_epoch, local_peer_id & outbox(seq=1).
    let restore_dir = TempDir::new().expect("restore temp dir");
    let backup_db_path = restore_dir.path().join("restored_lumi.sqlite");
    let backup_sql_path = backup_db_path.to_string_lossy().replace('\'', "''");
    dev_a
        .store
        .with_connection(|conn| {
            conn.execute_batch(&format!("VACUUM INTO '{backup_sql_path}';"))?;
            Ok(())
        })
        .expect("create file-level SQLite backup via VACUUM INTO");

    // Continue working on dev_a after the backup: upload Pack 2 and Pack 3 under the same peer_hmac.
    dev_a
        .store
        .commit_events(
            EventActor::User,
            &[sample_ingest_command("doc-bkp-2", "Post-Backup 2", "beta")],
        )
        .expect("commit doc-bkp-2");
    assert_eq!(dev_a.sync_now().await.expect("sync pack 2").pushed_packs, 1);

    dev_a
        .store
        .commit_events(
            EventActor::User,
            &[sample_ingest_command("doc-bkp-3", "Post-Backup 3", "gamma")],
        )
        .expect("commit doc-bkp-3");
    assert_eq!(dev_a.sync_now().await.expect("sync pack 3").pushed_packs, 1);

    // Simulate disaster recovery: open the older backup file, commit a brand-new local event
    // BEFORE syncing, and verify sync recovers own Packs 2 & 3 AND seals the new event at seq=4.
    let restored_store = Arc::new(UserStore::open(&backup_db_path).expect("open restored backup"));
    let restored_cas =
        Arc::new(CasBlobStore::new(restore_dir.path().join("blobs")).expect("open restored cas"));
    assert_eq!(
        restored_store.store_epoch().expect("restored epoch"),
        dev_a.store.store_epoch().expect("original epoch")
    );
    assert!(restored_store
        .get_document("doc-bkp-2")
        .expect("check missing doc-bkp-2 before sync")
        .is_none());

    restored_store
        .commit_events(
            EventActor::User,
            &[sample_ingest_command(
                "doc-bkp-4",
                "Post-Restore Local 4",
                "delta",
            )],
        )
        .expect("commit post-restore local event");

    let rep_recover = dev_a
        .coord
        .sync_now(
            Arc::clone(&restored_store),
            Arc::clone(&restored_cas),
            Arc::clone(&dev_a.vault),
        )
        .await
        .expect("sync after file-level SQLite restore");
    assert_eq!(rep_recover.pulled_packs, 2);
    assert_eq!(rep_recover.pulled_events_accepted, 2);
    assert_eq!(rep_recover.pushed_packs, 1);
    assert_eq!(rep_recover.pushed_events, 1);

    for id in ["doc-bkp-1", "doc-bkp-2", "doc-bkp-3", "doc-bkp-4"] {
        assert!(
            restored_store
                .get_document(id)
                .expect("query restored doc")
                .is_some(),
            "restored store missing {id}"
        );
    }

    // Independent peer dev_b pulls all 4 packs cleanly without sequence collision.
    let rep_b = dev_b.sync_now().await.expect("dev_b pull all 4 packs");
    assert_eq!(rep_b.pulled_packs, 4);
    for id in ["doc-bkp-1", "doc-bkp-2", "doc-bkp-3", "doc-bkp-4"] {
        assert!(
            dev_b
                .store
                .get_document(id)
                .expect("query dev_b doc")
                .is_some(),
            "dev_b missing {id}"
        );
    }

    // 4. Gate 2 Low 2: rotate_passphrase_with_policy never calls post_auth_reuse_checker
    //    when old_passphrase is wrong.
    let checker_calls = Arc::new(AtomicUsize::new(0));
    let calls_ref = Arc::clone(&checker_calls);
    let checker: e2ee::SharedPasswordReuseChecker = Arc::new(move |candidate: &str| {
        calls_ref.fetch_add(1, Ordering::SeqCst);
        Ok(candidate == "reused-account-login-pass")
    });

    let wrong_old = dev_a
        .coord
        .rotate_passphrase_with_policy(
            Arc::clone(&restored_store),
            Arc::clone(&dev_a.vault),
            RotateE2eePassphraseRequest {
                old_passphrase: "wrong-old-passphrase-attempt".to_owned(),
                new_passphrase: "reused-account-login-pass".to_owned(),
            },
            true,
            Some(Arc::clone(&checker)),
        )
        .await
        .expect_err("wrong old passphrase must fail before login-password reuse oracle");
    assert_eq!(wrong_old.code(), ErrorCode::CryptoFailed);
    assert_eq!(checker_calls.load(Ordering::SeqCst), 0);

    let reused_after_auth = dev_a
        .coord
        .rotate_passphrase_with_policy(
            Arc::clone(&restored_store),
            Arc::clone(&dev_a.vault),
            RotateE2eePassphraseRequest {
                old_passphrase: PASS_V1.to_owned(),
                new_passphrase: "reused-account-login-pass".to_owned(),
            },
            true,
            Some(checker),
        )
        .await
        .expect_err("valid old passphrase must still reject login-password reuse");
    assert_eq!(reused_after_auth.code(), ErrorCode::ValidationFailed);
    assert_eq!(checker_calls.load(Ordering::SeqCst), 1);
}
