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

## M4 — Reading Agent (Spoiler-Free), Local Knowledge Synthesis & Plugin Sandbox (Next)

- [ ] Coordinate-aware Reading Agent: `<reading_cursor>` context assembly, Spoiler Fence, `<source trusted="false">` prompt-injection defense
- [ ] Cross-stream & cross-book entity/highlight memory consolidation over SQLite FTS5 + offline `TF-IDF + TextRank` instant summaries
- [ ] Scheduled citation-linked daily digests
- [ ] QuickJS / WASM unified `Domains / Contributions / Services` plugin sandbox (UI + Agent shared contract)

## M5 — Plugin Registry, MCP Server & Mobile Builds

- [ ] Signed plugin registry & capability grants for the M4 `Domains / Contributions / Services` sandbox
- [ ] Built-in MCP Server & Agent `SKILL.md`
- [ ] Signed desktop bundles + Tauri Mobile (Android / iOS) release pipelines