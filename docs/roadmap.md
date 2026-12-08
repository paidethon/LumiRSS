# Roadmap (LumiRSS v3)

## M0 — Dual-Habitat Core & Foundation (Completed)

- [x] Archive legacy v2 branches to `archive/*` Git tags & clean repository tree
- [x] `crates/lumi-core`: SQLite WAL `ControlStore` & `UserStore`, `commit_events` + `rebuild_projections`, `chapter -> block -> sentence` coordinate indexer, FTS5 `trigram` search, `SsrfGuard`, `SecretVault`
- [x] `crates/lumid`: Single-binary Axum server with `rust-embed` Web assets, initial `/setup`, one-time expiring invites, isolated per-user SQLite stores, `/api/v1/*` & delta event sync endpoints
- [x] `crates/lumi-typegen` & `crates/lumi-cli`: Zero-drift TypeScript contract codegen and headless CLI
- [x] `packages/ui`, `apps/web`, `apps/desktop`: `@base-ui/react` primitives, `--lumi-*` themes (`stone-light`, `paper-ink`, `stone-dark`, `eink`), `HttpTransport` + `TauriIpcTransport`, 3-pane responsive shell, sentence focus mode, coordinate annotations

## M1 — Live Feed Ingestion & 24/7 Scheduler (Completed)

- [x] SSRF-safe fetching: DNS-rebinding-resistant resolver, redirect hop limits, streaming size caps, bounded timeouts
- [x] Conditional GET (`ETag` / `Last-Modified`) with `304` zero-parse short-circuit; `Retry-After` + exponential backoff (±20% jitter); per-host → global semaphores; `(scope_id, source_id)` ingestion singleflight
- [x] Unified `FeedParser` (RSS 2.0 / 1.0, Atom 1.0, JSON Feed 1.x); Readability full-text extract with `has_extracted_content` guard; coordinate re-anchoring on upgrade; OPML 2.0 idempotent import/export
- [x] `lumid` multi-tenant round-robin 24/7 scheduler; REST `/api/v1/sources/*`, `/api/v1/documents/extract`, `/api/v1/opml/*` + matching Tauri IPC
- [x] Desktop ↔ `lumid` HLC LWW bidirectional delta event sync (`origin_peer`, tombstones); byte-bounded multi-page catch-up (≤900 KiB); `source_fetch_states` / `sync_peers` preserved outside projection rebuild

## M2 — Universal Site Capture & Multi-Modal Views (Completed)

- [x] Four-stage `SiteDiscoveryEngine` (`DirectFeed` → `HtmlAlternateLink` → CMS heuristics / JSON-LD → `SiteCatalog` + declarative heuristics) with operator-only `LUMID_RSSHUB_BASE_URL` fixed-slug RSSHub bridge; declarative CSS `SiteCaptureRule` + embedded `SiteCatalog`; `SourceKind::WebCapture` scheduled like live feeds
- [x] Gallery masonry view, threaded forum view (source-scoped `thread_parent_id` + cycle-safe query-time `thread_root_id`), clean audio/video/podcast/HLS player with `ReadingCursor.media_position_ms` LWW cross-device resume (playback sync without auto-marking `is_read`)
- [x] On-device CJK Bigram / Latin stemmer TF-IDF anti-bubble rerank, 64-bit SimHash cross-source story deduplication, ReDoS-safe linear-time `IF-THEN` filter rules (command-expanded at ingest & manual apply), and `(published_at, id)` keyset cursor stream pagination (`AntiBubble` + `Chronological` sort modes)

## M3 — Bookshelf Unification, Offline Translation & E2EE Sync (Completed)

**Pillar 1 — Multi-chapter bookshelf, per-tenant CAS & newsletter mailbox**

- [x] Physical per-tenant CAS (`users/<uid>/blobs/<sha256[0..2]>/<sha256>`, `0600` on Unix) with `blob_objects` / `blob_upload_sessions` operational truth, resumable chunked upload (`init` → `PUT` chunk → `complete`, ≤32 active sessions, 200 MiB cap) and tenant projection reference authorization (`403 Forbidden` when unreferenced, retryable `404 BlobMissing` when referenced-but-unsynced); blob responses hardened with `application/octet-stream` + `nosniff` + `attachment` + `CSP: sandbox; default-src 'none'`
- [x] Hardened pure-Rust parsers: EPUB 2/3 (ZIP bomb 100:1 per-entry & cumulative, path traversal, symlink, duplicate/case-collision entry guard, `<!ENTITY` / internal-DTD XXE rejection, linear spine vs `linear="no"` nonlinear footnote chapters), PDF (`/JS` & `/OpenAction` stripping, pre-`lopdf` nesting pre-scan, object-walk depth guard), Markdown (`# H1` chapter splitting **outside** ```` ``` ````/`~~~` fences), and RFC 822 `.eml` + implicit-TLS IMAP puller (`mailbox.rs`, port 993 only, credentials in `SecretVault`, never logged)
- [x] Multi-part chapter event slicing (`ImportLibraryDocument` + `AttachLibraryChapter` ≤192 KiB per event on exact UTF-8 `char` boundaries; order-independent `apply_event` reassembly gated on `documents` + `library_document_meta` + `revision_id` + complete part set, verifying `expected_chapter_sha256` & `expected_char_count`) with $O(N)$ FTS5 book indexing, plus `foliate-js` EPUB CFI ↔ `(chapter_index, block_index, sentence_index)` bridge (`apps/web/src/lib/foliate-bridge.ts`)

**Pillar 2 — Non-destructive bilingual translation, offline dictionary & FSRS-5 vocabulary**

- [x] `SecretVault` v2 (`XChaCha20-Poly1305` encrypted secret values with machine-key derivation, one-way migration, no legacy fallback for malformed v2 envelopes) + `TranslationService` (`local_neural` offline engine plus BYOK OpenAI-compatible / DeepL / Anthropic / Ollama with zero-redirect `SsrfGuard`, origin-bound API keys, key-redacted errors), caching into operational `translation_blocks` keyed by `(content_sha256, chapter_index, block_index, block_sha256, target_lang, provider_id)` with **zero** mutation of `plain_text`, coordinates or `is_read`
- [x] Plaintext-sanitized offline dictionary (`dictionary_entries` + compiled-in `BUILTIN_CORE_DICTIONARY` + deterministic morphological lemma fallback) and the FSRS-5 vocabulary engine (`vc_<uuidv8>` derived from `(lang, normalized_lemma)`, pure `schedule_fsrs5_review` with 19 default weights, independent `(meta_hlc, meta_event_id)` and `(fsrs_hlc, fsrs_event_id)` LWW convergence so a late upsert cannot rewind a newer review)

**Pillar 3 — Lumi E2EE v3 lock-free WebDAV / S3 zero-knowledge sync**

- [x] `VaultManifestV3` (`argon2id` `m=65536 KiB, t=3, p=4`, `deny_unknown_fields`, strict **pre-KDF** parameter whitelist, 87-byte canonical binary AAD, versioned `vault.<gen>.json` passphrase rotation via `put_object_if_absent` + monotonic `min_wrap_generation` without re-encrypting packs/blobs, login-password reuse rejection)
- [x] Four domain-separated `HKDF-SHA256` subkeys (`k_pack_aead`, `k_blob_aead`, `k_path_hmac`, `k_head_mac`), write-ahead immutable `e2ee_outbox` (`sealed_bytes` eliminating retry nonce reuse), 72-byte-header `LPK1` chunked event packs, 84-byte-header `LBLOB1` 256 KiB framed encrypted blobs under an opaque `blob_path_hmac` key, `k_head_mac`-signed `PeerHeadManifest` + `peers/<hmac>/packs/` directory enumeration, `store_epoch` fork detection with automatic `local_peer_id` rotation, and `e2ee_processed_packs` echo suppression
- [x] WebDAV / S3 / memory object-store backends, per-tenant sync mutex, and the complete M3 projection vs operational table split preserved across `rebuild_projections()`

**Verification gates**

- [x] `pnpm check` green: docs allowlist (exactly 4 `.md` files), UI boundary lint, `pnpm typegen:check` zero contract drift, TypeScript, Vitest, `cargo fmt --check`, Clippy, and the full Cargo test suite
- [x] Gate coverage in `crates/lumi-core`: CAS reference authorization (`403`/`404`/byte ranges/`0600`), EPUB/PDF/Markdown/`.eml` hostile-input rejection, out-of-order multi-chapter + FSRS-5 convergence preserving operational tables, `LPK1`/`LBLOB1` tamper/truncation/cross-peer-transplant rejection, passphrase rotation preserving historical pack & blob decryption, `PeerHeadManifest` HMAC tamper detection, and forked same-`pack_seq` peer enumeration

## M4 — Reading Agent (Spoiler-Free), Local Knowledge Synthesis & Plugin Sandbox (Completed)

**Pillar 1 — Hard spoiler-fence reading agent**

- [x] Revision-bound `ReadingCursor` (`cursor.revision_id` client-supplied and **never** server-populated; missing → `400 ValidationFailed`, stale → `409 Conflict` for multi-chapter books; legacy `None` cursors gated by `(cursor_hlc, cursor_event_id) >= (meta.updated_hlc, meta.updated_event_id)`) plus whole-document fail-closed `FenceAnchor::resolve` over the `retrieval_spans` / `spans_fts` / `chapter_anchor_refs` / `chapter_fragment_offsets` index — an invalid cursor, revision or chapter yields **0 visible chapters**, never a best-effort window
- [x] Φ(C) block-clamped sentence slicing (strictly exclusive `char_end`, `reanchor_quote_exclusive`), monotonic 1-hop `Ref(C)` nonlinear footnote reachability, intra-chapter `TocEntry` gating by `block_index` / resolved `#fragment` offset (unresolvable fragment hidden), and complete omission of out-of-fence annotations and book-linked vocabulary cards (including `context_sentence`)
- [x] `FencedStoreView` kernel isolation with `agent/raw_access.rs` as the sole raw-SQL holder (`assemble_reading_context`, cross-document span/byte/entity caps) enforced statically by `pnpm lint:agent-fence`; `<source trusted="false">` prompt-injection isolation (control/zero-width/bidi stripping, NFKC-folded forged-tag detection, XML escaping) and buffer-then-deliver `OutputFenceGuard` + `verify_citations` (`[doc_id#c:b:s]`) returning `422 SpoilerFenceViolation` with zero leaked bytes — two-tier detection subtracting `V = VisibleText ∪ UserQuery`, `COMMON_ENGLISH_LEXICON` / `COMMON_CJK_LEXICON`, and letter+digit+hyphen canary identifiers so `mother-in-law` and `2024-01-01` never trip
- [x] Offline deterministic `TF-IDF + TextRank` summarization (zero network, zero pre-training priors) plus explicit-grant SSRF-safe zero-redirect BYOK / local Ollama engines with `SecretVault` keys, key-redacted errors and `LlmInvoke` output re-fenced before delivery

**Pillar 2 — Event-sourced knowledge synthesis, daily digests & Obsidian export**

- [x] Content-addressed `ke_<uuidv8>` / `kd_<uuidv8>` knowledge graph (`knowledge_entities`, `knowledge_edges`, `synthesis_notes`, `synthesis_note_anchors` as 100% rebuildable projections; `projection_schema_version = 4` auto-rebuilds upgraded M3 stores), stateless + per-actor command validation, forward-tolerant unknown-actor sync storage, tombstone-gated upserts that cannot resurrect a merged id, and atomic `merge_knowledge_entity` batches with `Agent` restricted to entity/edge upserts that never clobber user-curated descriptions
- [x] Scheduled citation-linked daily digests over a `FencedStoreView` window (≤20 unread stream items, ≤10 books, ≤30 in-fence due cards, ≤240 spans / 64 KiB) that never mark read, never advance a cursor and never write `domain_events`
- [x] Idempotent managed-block Obsidian / Markdown export (`POST /api/v1/synthesis/export`, `POST /api/v1/synthesis/export-zip`) with `<!-- LUMI:MANAGED:BEGIN sha256=… -->` user-section preservation, YAML frontmatter user-property merge, `export_state` ledger, Windows filename sanitization and per-document egress fence re-checks

**Pillar 3 — Zero-privilege plugin sandbox**

- [x] `PluginManifestV1` with dot-free `plugin_id` (`^[a-z0-9]([a-z0-9_-]{0,62})$`) and the declarative `Domains / Contributions / Services` contract plus `capabilities: []` zero-privilege default, installed into the operational `plugin_manifests` table
- [x] `CapabilityBroker` over `&FencedStoreView<'_>`: dot-free `plugin/<plugin_id>/secret/<secret_key>` vault isolation, per-request `PublicOnly` zero-redirect `NetworkFetchAllowlisted`, `ai_egress_grants`-gated `LlmInvoke` behind the buffered `OutputFenceGuard`, `403 Forbidden` default deny, and the FIFO-capped (`≤5,000`/plugin) deadlock-free `plugin_capability_audit` ledger on every `allow` / `deny`

**Pillar 4 — M3 carry-over hardening**

- [x] E2EE deep-history safety: `own_candidates` max `pack_seq` pre-scanned before the `MAX_PACKS_PER_PEER_PER_SYNC (1,024)` break and fed into `next_outbox_pack_seq`, with `e2ee_processed_packs` transferred atomically before `head.json`-covered `e2ee_outbox` rows are pruned
- [x] `lumid` per-tenant semaphores (`heavy_parse_semaphore = 2`, `blob_stream_semaphore = 4`) ahead of global (`4` / `16`) with `5s` → `429 RateLimited`, `15s` chunk read timeout and `120s` blob stream lease deadline
- [x] Eviction-proof 4-layer Argon2 rate limiting (`into_make_service_with_connect_info::<SocketAddr>()`, `LUMID_TRUSTED_PROXIES`-gated `X-Forwarded-For`, IPv4 `/32` & IPv6 `/64` buckets, fixed `[Mutex<TokenBucket>; 4096]` striped pre-Argon2 array on all four unauthenticated routes, authenticated `[Mutex<TokenBucket>; 1024]` on the passphrase routes) and dual-phase TOCTOU-proof `activate_invite` / `register_public` (`UPDATE … WHERE used_by IS NULL AND expires_at > ?2` requiring `rows_affected == 1` inside the post-hash `BEGIN IMMEDIATE` transaction)
- [x] Real-`build_router` Admin → Member demotion regression test asserting `403 Forbidden` on `/e2ee/unlock`, `/e2ee/rotate-passphrase` and `/e2ee/sync`, plus `E2eeVaultModal.tsx` dead-branch cleanup

**Verification gates**

- [x] `pnpm check` green: docs allowlist (exactly 4 `.md` files), UI boundary lint, `pnpm lint:agent-fence`, `pnpm typegen:check` zero contract drift (including `ErrorCode::SpoilerFenceViolation`), TypeScript, Vitest, `cargo fmt --check`, Clippy and the full Cargo test suite
- [x] Gate coverage in `crates/lumi-core` / `crates/lumid`: `m4_spoiler_fence_redteam.rs` (stale browser tab `revision_id` rejection, 70 → 35 chapter-merge protection, `mother-in-law` / `2024-01-01` non-canary specificity, EN/ZH false-positive sweep), `m4_synthesis_export_and_rebuild.rs`, `m4_plugin_sandbox_and_actors.rs`, concurrent `activate_invite` single-winner race, and the M3 carry-over regressions

## M5 — Plugin Registry, WASM/QuickJS Bytecode Host, MCP Server & Mobile Builds (Next)

- [ ] Signed plugin registry (manifest signing, verification and versioned distribution) layered on the M4 `PluginManifestV1` + `CapabilityBroker` + declarative `Domains / Contributions / Services` sandbox
- [ ] QuickJS / WASM bytecode execution engine behind `PluginHost`, promoting M4's declarative contributions to sandboxed bytecode with fuel/memory limits while keeping the same `plugin_capability_audit` ledger and zero-privilege `403` default deny
- [ ] Built-in MCP Server & Agent `SKILL.md`
- [ ] Signed desktop bundles + Tauri Mobile (Android / iOS) release pipelines