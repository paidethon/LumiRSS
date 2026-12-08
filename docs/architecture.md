# Architecture (LumiRSS v3.0.0 GA)

> Authoritative SSOT for how LumiRSS `v3.0.0` (GA) works today. Milestone history and completion gates live in [roadmap.md](roadmap.md).

## 1. Dual-Habitat Core Topology

```text
                ┌──────────────────────────────────────────────────────┐
                │            apps/web (React 19 + @lumi/ui)            │
                │  SidebarPane · FastStreamPane · CalmReaderPane       │
                │  Gallery · ThreadedForum · MediaPlayer (multi-modal) │
                └──────────────┬────────────────────────┬──────────────┘
                               │ HttpTransport          │ TauriIpcTransport
                               ▼ (/api/v1/*)            ▼ (IPC invoke)
                ┌──────────────────────────┐  ┌────────────────────────┐
                │   crates/lumid (Server)  │  │ apps/desktop (Tauri 2) │
                │  control.sqlite + Auth   │  │  Offline · Sync w/     │
                │  TenantStorePool (uid)   │  │  remote lumid (Bearer) │
                │  24/7 multi-tenant       │  └───────────┬────────────┘
                │  ingestion scheduler     │              │
                └──────────────┬───────────┘              │
                               └────────────┬─────────────┘
                                            ▼
                         ┌─────────────────────────────────────┐
                         │      crates/lumi-core (Rust)        │
                         │  • SQLite WAL + Schema Guard        │
                         │  • commit_events + Projections      │
                         │  • SafeHttpFetcher (SSRF-safe DNS)  │
                         │  • FeedParser (RSS/Atom/JSON Feed)  │
                         │  • SiteDiscoveryEngine (4-stage)    │
                         │  • SiteCaptureEngine (CSS rules +   │
                         │    SiteCatalog · WebCapture polls)  │
                         │  • IntelligenceEngine (Bigram/      │
                         │    TF-IDF rerank · SimHash dedup)   │
                         │  • RulesEngine (IF-THEN regex rules)│
                         │  • Keyset document stream queries   │
                         │  • Readability + Coordinate Re-Anchor│
                         │  • OpmlService · IngestionCoordinator│
                         │  • DesktopSyncCoordinator           │
                         │  • Chapter/Block/Sentence Offsets   │
                         │  • FTS5 trigram + LIKE Fallback     │
                         │  • SsrfGuard + 0600 SecretVault     │
                         │  • CasBlobStore · LibraryParsers    │
                         │  • NewsletterMailbox · Translation  │
                         │  • Dictionary · FSRS-5 Vocab · E2EE │
                         │  • ReadingAgent (FencedStoreView +  │
                         │    Φ(C) fence · OutputFenceGuard)   │
                         │  • Synthesis (entities · edges ·    │
                         │    notes · digests · ObsidianExport)│
                         │  • PluginSandbox (ManifestV1 ·      │
                         │    Ed25519 Pkg/Registry · wasmi     │
                         │    wasm32 Host · Taint/Breaker)     │
                         │  • McpServer (ScopedFencedView ·    │
                         │    JSON-RPC 2.0 · 9 tools · SKILL)  │
                         │  • OnlineHotBackup (VACUUM INTO +   │
                         │    CAS guard · defensive verify)    │
                         └─────────────────────────────────────┘
                                           ▲
                         ┌─────────────────┴───────────────────┐
                         │      crates/lumi-cli (headless)      │
                         │  discover · preview-capture · rules  │
                         │  library · dictionary · vocab · e2ee │
                         │  agent · synthesis · plugin sign/    │
                         │  trust/registry · mcp serve/skill    │
                         │  backup create/verify                │
                         └─────────────────────────────────────┘
```

`lumid` runs a round-robin 24/7 scheduler across tenants; `apps/desktop` uses the **same** ingestion and sync pipeline locally (offline) or against a remote `lumid` instance. Shells never duplicate fetch/parse/ingest logic.

**REST, IPC & CLI surface**:

| Area | `lumid` REST | Tauri IPC | `lumi` CLI |
| :--- | :--- | :--- | :--- |
| Feeds & OPML | `POST …/sources/subscribe`, `…/refresh`, `…/documents/extract`, `GET/POST …/opml/*` | matching `lumi_*` invokes | — |
| Site capture | `POST …/sources/discover`, `…/preview-capture`, `…/subscribe-capture`, `GET …/sources/catalog` | matching invokes | `discover`, `preview-capture` |
| Stream | `POST`/`GET `/api/v1/documents/stream`, `GET …/documents/detail` | matching invokes | — |
| Rules | `GET …/rules`, `POST …/rules/apply` | matching invokes | `rules list`, `rules apply` |
| Bookshelf & CAS | `POST …/blobs/uploads`, `PUT …/blobs/uploads/{upload_id}`, `POST …/blobs/uploads/{upload_id}/complete`, `GET …/blobs/{sha256}` (`Range`), `POST …/library/import`, `GET …/documents/{id}/chapters/{idx}`, `GET/PUT …/mailbox/imap`, `POST …/mailbox/imap/pull` | matching invokes | `library import`, `library chapters` |
| Translation | `GET/POST …/translation/providers`, `DELETE …/translation/providers/{id}`, `POST …/translation/blocks` | matching invokes | `translate` |
| Dictionary & Vocab | `GET …/dictionary/lookup`, `POST …/dictionary/import`, `GET …/vocab/cards`, `GET …/vocab/stats`, `POST …/vocab/review` | matching invokes | `dictionary lookup`, `dictionary import`, `vocab stats`, `vocab list`, `vocab add`, `vocab review` |
| E2EE sync | `GET …/e2ee/status`, `POST …/e2ee/configure`, `…/e2ee/unlock`, `…/e2ee/rotate-passphrase`, `…/e2ee/sync` | matching invokes | `e2ee status`, `e2ee init`, `e2ee unlock`, `e2ee rotate-passphrase`, `e2ee sync` |
| Reading Agent | `GET/PUT …/agent/fence-settings`, `POST …/agent/context`, `…/agent/summarize`, `…/agent/cards`, `…/agent/ask`, `GET …/agent/threads`, `…/agent/threads/{id}`, `GET/POST …/ai/providers`, `DELETE …/ai/providers/{id}`, `GET/POST …/ai/egress-grants`, `DELETE …/ai/egress-grants/{id}` | matching invokes | `agent` |
| Synthesis & digests | `GET …/synthesis/graph`, `POST …/synthesis/extract`, `…/synthesis/proposals/{id}/confirm`, `…/synthesis/proposals/{id}/discard`, `…/synthesis/entities/merge`, `GET …/synthesis/digests`, `POST …/synthesis/digests/generate`, `…/synthesis/export`, `…/synthesis/export-zip` | matching invokes | `synthesis` |
| Plugin sandbox & registry | `GET/POST …/plugins`, `POST …/plugins/package`, `DELETE …/plugins/{id}`, `POST …/plugins/{id}/grants`, `…/plugins/{id}/evaluate`, `…/plugins/{id}/secrets`, `GET …/plugins/audit`, `GET/POST …/plugins/trust-roots`, `DELETE …/plugins/trust-roots/{key_id}`, `POST …/plugins/registry/fetch`, `…/plugins/registry/install` | matching invokes | `plugin` (`keygen`, `sign`, `verify`, `trust-*`, `install-package`, `registry-*`, `grant`, `eval`, `uninstall`, `audit`) |
| MCP server | `POST …/mcp` (scoped `lumi_mcp_` PAT only), `GET …/mcp/skill`, `GET/POST …/auth/mcp-tokens`, `DELETE …/auth/mcp-tokens/{id}`, `POST …/auth/mcp-tokens/revoke-all` | `lumi_get_mcp_skill` (Desktop uses offline `stdio`) | `mcp serve`, `mcp skill` |
| Hot backup | `POST …/maintenance/backup-selfcheck` | `lumi_backup_selfcheck`, `lumi_create_local_backup`, `lumi_verify_local_backup` | `backup create`, `backup verify` |

## 2. Data & Isolation Model

| Store | Schema Kind | Ownership |
| :--- | :--- | :--- |
| `<data_dir>/control.sqlite` (`lumid` only) | `"control"` | `users` (Argon2id), `sessions` (SHA-256), `invites` (one-time SHA-256), `mcp_access_tokens` (scoped MCP PAT SHA-256 hashes), `server_plugin_trust_roots` (admin publisher roots + permanent revocation tombstones), `instance_settings`, `audit_log` |
| `<data_dir>/users/<uid>/lumi.sqlite` (`lumid`) or `<app_data>/lumi.sqlite` (Desktop) | `"user"` | See projection vs operational tables below |
| `<data_dir>/users/<uid>/blobs/<sha256[0..2]>/<sha256>` (`lumid`) or `<app_data>/blobs/…` (Desktop) | Per-tenant CAS (`CasBlobStore`) | Content-addressed EPUB/PDF/Markdown/`.eml` originals; `0600` on Unix, staged in `<blobs_root>/.incoming/<upload_id>.part` before atomic rename |
| `secrets.json` (`0600`) | File vault (`SecretVault`) | Desktop Bearer `session_token` for remote `lumid`; upstream/AI secrets — **strictly excluded** from SQLite & `domain_events` |

### `"user"` (`lumi.sqlite`) tables

**Deterministic domain projections** (100% rebuildable via `rebuild_projections()` from `domain_events` only):

`sources`, `subscriptions`, `documents`, `document_states`, `document_coordinates`, `document_view_overrides`, `annotations`, `source_capture_rules`, `filter_rules`, `deleted_tombstones`, `documents_fts`, `library_document_meta`, `document_chapters`, `document_chapter_parts`, `vocab_cards`, `vocab_reviews`, `knowledge_entities`, `knowledge_edges`, `synthesis_notes`, `synthesis_note_anchors`

`source_capture_rules` and `document_view_overrides` intentionally carry **no foreign keys** to `sources` / `documents` so out-of-order multi-peer sync and tombstone replay tolerate missing parent rows without aborting `apply_event`.

**Operational watermarks** (no foreign-key cascade; **retained** across projection rebuilds so conditional HTTP state and sync cursors are not replayed into the event stream):

| Table | Purpose |
| :--- | :--- |
| `source_fetch_states` | Per-source `etag`, `last_modified`, `effective_url`, `backoff_until`, `consecutive_failures`, `next_poll_at` |
| `sync_peers` | Remote `store_epoch`, push/pull cursors for multi-peer delta sync |
| `blob_objects`, `blob_upload_sessions` | CAS truth (`state ∈ {incoming, ready}`, `received_bytes`, `mime`) and resumable chunked upload sessions (≤32 active per tenant) |
| `translation_blocks`, `translation_jobs` | Translation cache keyed by `(content_sha256, chapter_index, block_index, block_sha256, target_lang, provider_id)` plus the `queued → running → done/failed` job queue |
| `translation_providers`, `translation_provider_runtime` | BYOK provider config (never the API key) and per-provider failure/backoff/latency runtime state |
| `dictionary_entries` | Imported dictionary corpus (`TSV` / ECDICT `CSV` / `JSON`); the built-in core dictionary is compiled in |
| `e2ee_config`, `e2ee_peers`, `e2ee_processed_packs`, `e2ee_outbox`, `e2ee_synced_blobs` | Vault config/`store_epoch`/cursors, known peers, echo-suppression ledger, write-ahead sealed pack outbox, synced-blob ledger |
| `retrieval_spans`, `spans_fts`, `chapter_anchor_refs`, `chapter_fragment_offsets`, `retrieval_index_state` | Revision-bound sentence-span index (`char_start`/`char_end` strictly exclusive) backing the spoiler fence; materialized per `revision_id` + `content_sha256` by `ensure_document_index_fresh`, never re-derived from `domain_events` |
| `fence_settings`, `fence_watermarks` | Per-store `FenceStrictness`, footnote/media inclusion policy and the local monotonic watermark that keeps fence policy **out of** the synced event stream |
| `agent_threads`, `agent_messages`, `agent_proposals` | Agent conversation log and pending proposal drafts; a confirmed proposal commits as `EventActor::User` domain events |
| `ai_providers`, `ai_provider_runtime`, `ai_egress_grants`, `ai_egress_log` | BYOK provider config (never the key), per-provider failure/backoff/latency, explicit per-purpose egress grants, and the append-only egress ledger |
| `daily_digests`, `cluster_runs`, `topic_clusters`, `entity_mentions` | Scheduled digest snapshots, clustering run cursors, cluster membership and mention offsets — regenerable, never authoritative over `knowledge_*` projections |
| `export_targets`, `export_state` | Obsidian/Markdown export destinations plus the managed-block `sha256` ledger that makes re-export idempotent |
| `plugin_manifests`, `plugin_grants`, `plugin_capability_audit`, `local_plugin_trust_roots`, `plugin_registry_watermarks` | Installed `PluginManifestV1` rows (with `manifest_raw_json`, `wasm_bytecode`, `publisher_key_id`, `publisher_pubkey_fingerprint`, `signature_verified`, `signed_at`), granted capability sets, FIFO-capped (`≤5,000`/plugin) `allow`/`deny` audit ledger, DesktopLocal permanent tombstone trust roots, and monotonic per-`(registry_url, publisher_key_id)` registry sequence watermarks |

`sources` (feed/site metadata) and `subscriptions` (folder, `view_mode`, mute/pause) remain strictly decoupled.

## 3. Event-Sourced Projections, Readability & Multi-Peer Sync

- Every domain mutation enters `UserStore::commit_events(actor, commands)` inside a single `BEGIN IMMEDIATE` transaction, appending `DomainEvent` rows (`seq`, `event_id`, monotonic `hlc_ts`, `actor`, `command_json`, optional `origin_peer`) and immediately updating read projections.
- **Multi-peer protocol**: `PROTOCOL_VERSION = 2`. Peers on older protocol versions receive `ErrorCode::UpgradeRequired`. Unknown future `DomainCommand` variants deserialize to `DomainCommand::Unknown` and are skipped during apply for forward tolerance.
- **HLC LWW**: Field- and entity-level last-writer-wins using hybrid logical clocks, with **total** tie-breaking on `(hlc_ts, event_id)` where timestamps collide (`updated_event_id` / `deleted_event_id` on competing writes). `deleted_tombstones` converges deletes. `domain_events.origin_peer` records the originating sync peer and suppresses echo re-application. Each event applies under a `SAVEPOINT` for isolation; remote HLC timestamps more than five minutes in the future are clamped (`effective_hlc <= now + 5 min`) so skewed peer clocks cannot poison future writes.
- **Feed vs extracted content**: `IngestDocument` is idempotent on `feed_content_hash` / v2 backward-compatible content hashing with deterministic UUIDv8 `event_id`. `AttachExtractedContent` upgrades body via Readability and sets `has_extracted_content = 1` so later feed poll cycles cannot overwrite full text with summaries.
- **Multi-modal ingest**: `IngestDocument` carries `attachments_json` (`MediaAttachment`), source-scoped `thread_parent_id`, and SimHash for story clustering. `thread_root_id` is resolved at query time (cycle-safe, depth-capped). Per-document presentation mode is `SetDocumentViewMode` → `document_view_overrides`, not embedded in ingest events.
- **`IF-THEN` filter rules**: `filter_rules` projection stores `validation_state` (`valid` / `invalid`). Rules are **command-expanded** at initial ingest (`commit_feed_poll_success`) and on `POST /api/v1/rules/apply`, emitting explicit `IngestDocument` side-effects and `SetDocumentState` / `SetDocumentViewMode` events. `apply_event` never reads live `filter_rules` during replay — it stays **100% pure and infallible** on the event stream.
- **Deterministic plain-text coordinates**: Before events, `normalize_plain_text` runs (preserving `U+200D` ZWJ / `U+200C` ZWNJ). Rust `chars()` and frontend `Array.from(plainText)` share **Unicode scalar value** code-point offsets. On full-text upgrade, `coordinates::build_coordinates` recomputes offsets and **re-anchors** existing annotations by matching `quote_text`.
- Reading cursor merges by `progress_observed_at` (last-observed clock wins; supports forward reading and intentional backward page turns). `ReadingCursor.media_position_ms` uses the same LWW semantics for audio/video/HLS resume **without** auto-marking `is_read`.

### Live ingestion, 24/7 scheduler & desktop delta sync

| Mechanism | Behavior |
| :--- | :--- |
| Conditional GET | `If-None-Match` / `If-Modified-Since` → `304` short-circuit (zero parse) |
| Backoff | `Retry-After` honored; exponential backoff with ±20% jitter |
| Concurrency | Per-host then global semaphores (avoid head-of-line blocking); interactive discovery/preview pool `MAX_INTERACTIVE_CONCURRENCY = 4`, `MAX_DISCOVERY_FETCHES_TOTAL = 8` |
| Singleflight | `(scope_id, source_id)` RAII guard prevents re-entrant poll of the same source |
| `WebCapture` | Declarative CSS list rules polled on the same scheduler as RSS/Atom/JSON feeds |
| Stream pagination | `(published_at DESC, id DESC)` keyset cursor; optional anti-bubble TF-IDF rerank and SimHash story collapse in-process |
| `lumid` scheduler | Cross-tenant round-robin 24/7 poll loop |
| Desktop sync | Byte-bounded pages (≤900 KiB), multi-page catch-up after disconnect; fetch leadership can move between desktop and server |

## 4. Security Boundaries

- **CSRF & Session Security**: `lumid` accepts `Authorization: Bearer` or `HttpOnly; SameSite=Lax` session cookies, verifying `Origin == Host` on mutating cookie requests. First-run `/api/v1/auth/setup` atomically locks once the first admin exists.
- **SSRF Defense** (`SafeHttpFetcher` + `SsrfGuard`):
  - `AllowlistPolicy::{PermitOperatorAllowlist, PublicOnly}` **dual-resolver** confused-deputy defense: URLs discovered inside untrusted HTML/JSON-LD/CMS probes use `PublicOnly` and cannot reach operator allow-listed internal `(host, port)` services even when the server process is allow-list-capable.
  - Non-blocking `validate_url_syntax` plus connection-time fail-closed `SsrfSafeDnsResolver` (closes DNS-rebinding TOCTOU).
  - Blocks IPv4 private/loopback/metadata/CGNAT and IPv6 local-use NAT64 (`64:ff9b:1::/48`), Well-Known NAT64 (`64:ff9b::/96`) carrying embedded reserved IPv4 addresses, 6to4, Teredo, and IPv4-compatible embedded private addresses unless explicitly allow-listed by `(host, port)`.
  - Per-hop redirect validation (max 5 hops): no public redirect into allow-listed internal `(host, port)` services; default ban on `https` → `http` downgrade.
  - Operator-only RSSHub bridge: base URL from `LUMID_RSSHUB_BASE_URL` (never arbitrary client URLs); slug templates are fixed single-segment `^[A-Za-z0-9_.-]{1,64}$`.
  - External API responses use generic `SsrfBlocked` messages (no internal host leakage).
  - Streaming decompression caps & CPU isolation: Feed **8 MiB**, Readability/capture HTML **4 MiB** (2 MiB per-capture output cap), whole-chain timeout **25s**; XML/HTML parsing, Readability DOM cleaning (`MAX_DOM_RENDER_DEPTH = 128`), and capture DOM walks run on semaphore-bounded `spawn_blocking` workers.
  - `SyncHttpClient` (desktop sync) disables redirects to prevent Bearer token leakage on redirect chains.
- **Declarative capture guard** (`SiteCaptureRule`): pure CSS selector AST only — **no** `:has()`, **no** dynamic script eval. Selector length ≤256 bytes, ≤8 comma branches; DOM depth ≤128, ≤50,000 nodes; nested matched item containers deduplicated; validated with `scraper::Selector::parse` before save and execute.
- **ReDoS-safe rules** (`RulesEngine`): `regex::RegexBuilder` with `size_limit = 64 KiB`, `dfa_size_limit = 1 MiB`, `nest_limit = 32`; patterns ≤512 bytes; condition evaluation slices UTF-8 haystacks ≤64 KiB; linear-time Rust `regex` engine only.
- **Referrer privacy**: global `Referrer-Policy: no-referrer` on `lumid` responses; Web/Tauri shell `<meta name="referrer" content="no-referrer">`; media elements set `referrerPolicy="no-referrer"`.
- **HTML & media sanitization**: `sanitizeArticleHtml` runs DOMPurify as the final boundary before React rendering, stripping scripts/iframes/handlers, forbidding `svg`, non-raster `data:` URLs, private/loopback media hosts, and `autoplay` (allowing inline raster `data:image/*` bitmaps), and enforcing `rel="noopener noreferrer"` on links. `MediaAttachment` URLs are `http`/`https` only (no userinfo) in Rust and UI (`isSafeMediaHttpUrl`).

## 5. M3 Pillar 1 — Multi-Chapter Bookshelf, Per-Tenant CAS & Newsletter Mailbox

### 5.1 Physical per-tenant CAS

`CasBlobStore` owns exactly one `blobs_root` per tenant (`<data_dir>/users/<uid>/blobs`), so no blob path can ever cross a tenant boundary:

```text
users/<uid>/blobs/<sha256[0..2]>/<sha256>   # finalized, 0600 on Unix
users/<uid>/blobs/.incoming/<upload_id>.part # staged chunks, 0600 on Unix
```

- `sha256` is strictly validated as 64 lowercase hex chars before it is joined into a path, and the `[0..2]` shard keeps directories small. `MAX_BLOB_BYTES = 200 MiB`.
- **Resumable chunked upload** is an operational protocol, not an event: `POST …/blobs/uploads` opens a session (idempotent fast-path returns an immediately `ready` session when the verified blob already exists), `PUT …/blobs/uploads/{upload_id}` appends chunks while tracking `received_bytes`, and `POST …/blobs/uploads/{upload_id}/complete` verifies total length and SHA-256 before the atomic `rename` into the CAS path. Sessions live in `blob_upload_sessions` with `MAX_ACTIVE_UPLOADS_PER_STORE = 32`; `blob_objects` is the authoritative `incoming → ready` state machine and `gc_orphan_staging` reclaims abandoned staging files.
- **Tenant projection reference authorization** (`authorize_and_read_range`): a locally present, hash-verified blob is still refused with `ErrorCode::Forbidden` (HTTP 403) unless a `library_document_meta` row in *this* store references that SHA-256. A referenced-but-unsynced blob returns the retryable `ErrorCode::BlobMissing` (HTTP 404) so multi-peer catch-up can retry instead of failing hard. Byte ranges (`Range: bytes=…`) are clamped and answered with `206 Partial Content` + `Content-Range`.
- **Blob responses are inert by construction**: `Content-Type: application/octet-stream`, `X-Content-Type-Options: nosniff`, `Content-Disposition: attachment`, and `Content-Security-Policy: sandbox; default-src 'none'` — a hostile EPUB/PDF can never be interpreted as same-origin active content.

### 5.2 Hardened pure-Rust parsers

All parsing is pure Rust (no shelling out, no `libxml2`, no `pdfium`), `MAX_ARCHIVE_BYTES = 200 MiB`, `MAX_CHAPTERS_PER_BOOK = 5_000`, `LIBRARY_PARSER_VERSION = 1`:

| Format | Guard rails |
| :--- | :--- |
| EPUB 2 / 3 | Full-archive pre-scan **before** extraction: ≤4096 entries, path-traversal & absolute-path rejection, symlink rejection, duplicate and ASCII case-collision entry rejection (raw central-directory scan, so an `IndexMap` can never silently collapse duplicates), per-entry and cumulative decompression ratio ≤100:1 (ZIP bomb). XML is rejected if it contains `<!ENTITY` or an internal DTD subset (`[` inside `<!DOCTYPE …>`), while standard EPUB 2 `<!DOCTYPE html PUBLIC …>` external DTD declarations stay legal — external DTDs are never resolved. Linear spine items are numbered first, then `linear="no"` items (footnotes/endnotes) are appended as nonlinear chapters |
| PDF | Pathological bracket/dict/paren nesting is rejected *before* entering `lopdf`; the object walk is depth-guarded; `/JS`, `/JavaScript`, `/OpenAction` and `/AA` actions are stripped so a document cannot carry executable launch/auto actions |
| Markdown | `# H1` headings split chapters **only outside** ```` ``` ```` / `~~~` fenced code blocks (fence char + run length tracked); renders through `pulldown-cmark` and then the same chapter sanitizer |
| RFC 822 `.eml` | `MAX_EML_BYTES = 8 MiB`, MIME depth ≤16, ≤64 parts, per-part ≤8 MiB, inline images ≤256 KiB each / ≤2 MiB total, `MAX_HTML_RENDER_DEPTH = 128` & ≤50 000 nodes on the render walk |

`parse_library_bytes` + `detect_library_format` pick the parser; `sanitize_book_chapter_html` is the shared final HTML boundary for every format (same DOMPurify-equivalent Rust allow-list semantics as article bodies, plus a per-chapter inline-image byte budget).

**Newsletter mailbox** (`mailbox.rs`): `parse_rfc822_eml` yields a sanitized single-chapter document plus a 280-char summary; `import_eml_bytes` / `build_newsletter_import_batch` reuse the *same* library event pipeline with a revision-stable `newsletter_document_id` / `newsletter_revision_id`. The optional **implicit-TLS IMAP puller** (`pull_imap_newsletters`, port 993 only, `rustls` + `webpki-roots`) resolves through the SSRF-pinned DNS resolver, caps `MAX_IMAP_MESSAGES = 32` per pull and `MAX_IMAP_RESPONSE_BYTES = 64 MiB`, and keeps credentials out of SQLite: the config lives in the `imap.config` `SecretVault` entry and the password under a per-`(host, port, username)` vault key, never logged and never in `domain_events`.

### 5.3 Multi-part chapter event slicing & the `foliate-js` bridge

A book is imported as **two event families**, both ≤`MAX_SINGLE_EVENT_JSON_BYTES = 192 KiB` per event:

- `ImportLibraryDocument` — document shell: format, `blob_sha256`/`blob_mime`/`blob_bytes`, `total_chapters`, `linear_chapters`, TOC, `language`/`isbn`/`publisher`, `revision_id`.
- `AttachLibraryChapter` — one *part* of one chapter: `chapter_index`, `part_index`/`total_parts`, `content_html_part`, `plain_text_part`, `is_nonlinear`, `source_href`, `chapter_key`, and the optional `expected_chapter_sha256` / `expected_char_count` seal.

Slicing happens on **exact UTF-8 `char` boundaries** — a part is never cut mid-scalar, so `plain_text_part` concatenation is byte-identical to the original chapter text. `apply_event` writes parts into `document_chapter_parts` under `(document_id, revision_id, chapter_index, part_index)` with HLC LWW per part, and `try_materialize_library_chapter` reassembles them **order-independently**: it only emits the `document_chapters` row once `documents` **and** `library_document_meta` exist, `meta.revision_id` matches, `chapter_index < meta.total_chapters`, and every part `0..total_parts` is present. Reassembly verifies `expected_chapter_sha256` and `expected_char_count` when supplied, so a truncated or interleaved peer stream can never materialize a corrupt chapter. FTS5 book indexing is refreshed **$O(N)$ once** per chapter materialization (not per part).

`apps/web/src/lib/foliate-bridge.ts` (+ vendored `foliate-js` CFI module) bridges EPUB CFI ↔ Lumi coordinates: `lumiCoordinateToCfi` / `cfiToLumiCoordinate` map `(chapter_index, block_index, sentence_index)` to and from `cfiFromSpineAndOffset` / `tryParseCfi` / `collapseCfi`, so annotations, reading cursor and vocabulary cards keep working whether the reader is `foliate-js` or the native coordinate renderer.

## 6. M3 Pillar 2 — Non-Destructive Bilingual Translation, Offline Dictionary & FSRS-5 Vocabulary

### 6.1 `SecretVault` v2

The file vault is now an authenticated envelope, not a JSON map: `XChaCha20-Poly1305` with `AAD = b"lumi:secret-vault:v2:"` and `HKDF` `info = b"lumi:secret-vault:v2:aead"`, key material derived from a machine-bound master key. Legacy plaintext vaults migrate once (`migrate_to_v2`); a `version` field that is present but not a valid v2 envelope is a hard error and **never** falls back to legacy parsing.

### 6.2 `TranslationService`

- **Engines**: the offline `local_neural` provider (`LOCAL_PROVIDER_ID`, deterministic gloss engine, no network at all) plus BYOK `openai_compatible` / `deepl` / `anthropic` / `ollama`.
- **Zero-redirect transport**: every remote call uses `reqwest` with `redirect::Policy::none()` under the `SsrfGuard`; Ollama is the only kind allowed to target a private endpoint, and only when the caller explicitly opted in (`can_allow_private_endpoint(habitat, role)`).
- **Origin-bound API keys**: the key is stored under `translation.provider.<provider_id>.origin.<sha256(origin)>`, so re-pointing a provider's `endpoint_url` at a different origin cannot leak the previous origin's credential. Errors are key-redacted.
- **Operational cache only**: results land in `translation_blocks` keyed by `(content_sha256, chapter_index, block_index, target_lang, provider_id)` with `block_sha256` re-verified, so a stale translation can never be served for edited text. Translation **never** mutates `plain_text`, coordinates, `is_read` or any projection — the bilingual view is a pure overlay.

### 6.3 Offline dictionary

`dictionary_entries` holds imported corpora (`import_dictionary_corpus`: TSV / StarDict TSV / ECDICT CSV / JSON, ≤32 MiB, ≤200 000 rows) behind `BUILTIN_CORE_DICTIONARY`, a compiled-in core lexicon that works with zero imports. `normalize_query` + `candidate_lemmas` provide a deterministic morphological lemma fallback (`-s`, `-es`, `-ed`, `-ing`, `-ly`, irregular forms) so `lookup_word` still answers for inflected surface forms; definitions are `strip_html_to_plain_definition`-sanitized and capped (`MAX_DEFINITION_CHARS = 2048`), suggestions capped at `MAX_SUGGESTIONS = 20`.

### 6.4 FSRS-5 vocabulary engine

- Card identity is deterministic: `vc_<uuidv8>` derived from `(lang, normalized_lemma)` (`deterministic_vocab_card_id`), so two peers that star the same word converge on the same row instead of duplicating it. `MAX_VOCAB_CARDS = 10 000`.
- `schedule_fsrs5_review` is a **pure** function over `FsrsMemoryState` using `FSRS5_DEFAULT_WEIGHTS` (19 weights), `FSRS5_DESIRED_RETENTION = 0.90`, `FSRS5_DECAY = -0.5`, `FSRS5_FACTOR = 19/81`; `retrievability` / `interval_days` are pure helpers. Ratings are `again | hard | good | easy`.
- **Two independent LWW registers per card**: metadata fields (`word`, `normalized_lemma`, `phonetic`, `definition`, `translation`, document coordinates, `context_sentence`, `source_title`) converge on `(meta_hlc, meta_event_id)`, while FSRS scheduling state converges on `(fsrs_hlc, fsrs_event_id)`. A late-arriving `UpsertVocabCard` therefore cannot rewind a newer `RecordVocabReview`, and a late review cannot resurrect stale metadata — `vocab_reviews` is an append-only review log (`event_hlc`, `event_id`) replayed with the same tie-break.

## 7. M3 Pillar 3 — Lumi E2EE v3 Lock-Free WebDAV / S3 Zero-Knowledge Sync

### 7.1 `VaultManifestV3`

`vault.json` is `VaultManifestV3` with `deny_unknown_fields` and `VAULT_MANIFEST_VERSION = 3`:

- **KDF**: `argon2id` (`VAULT_KDF_ALG_ID_ARGON2ID = 1`) with `m = 65 536 KiB`, `t = 3`, `p = 4`, `out = 32`, 32-byte salt. The KDF parameter block is validated against a **strict pre-KDF whitelist** before any key derivation runs — an attacker-supplied manifest cannot ask for `m = 1` or `t = 1` to make an offline guess cheap.
- **AAD**: master-key wrapping uses the fixed 87-byte canonical binary AAD (`canonical_vault_aad`, `VAULT_AAD_LEN = 87`) covering version, KDF params, salt, `vault_id` and wrap generation.
- **Passphrase rotation without re-encryption**: rotation writes an immutable `vault.<wrap_generation>.json` via `put_object_if_absent` *before* updating `vault.json`, then read-verifies and monotonically bumps `min_wrap_generation`. Historical packs/blobs stay decryptable because `K_master` — not the passphrase — is what wraps them.
- **Login-password reuse rejection**: `validate_new_passphrase` runs a `PasswordReuseChecker` callback supplied by the multi-tenant shell, so `lumid` refuses an E2EE passphrase equal to the account login password (`MIN_PASSPHRASE_CHARS = 10`, `MAX_PASSPHRASE_BYTES = 4096`). `verify_remote_vault_pin` guards remote-PIN flows in constant time.

### 7.2 Four domain-separated subkeys

`E2eeVaultKeys::derive` runs `HKDF-SHA256(salt = vault_id, ikm = K_master)` and produces exactly four subkeys — no more:

| Subkey | HKDF `info` | Use |
| :--- | :--- | :--- |
| `k_pack_aead` | `lumi:e2ee:v3:pack-aead` | `XChaCha20-Poly1305` for `LPK1` event packs |
| `k_blob_aead` | `lumi:e2ee:v3:blob-aead` | `XChaCha20-Poly1305` for `LBLOB1` blob frames |
| `k_path_hmac` | `lumi:e2ee:v3:path-hmac` | opaque object-path / peer / blob-path HMACs |
| `k_head_mac` | `lumi:e2ee:v3:head-mac` | `PeerHeadManifest` MAC |

`K_master` is cached exclusively inside the `SecretVault` v2 envelope and is zeroized on drop.

### 7.3 Write-ahead outbox, `LPK1` packs & `LBLOB1` blobs

- **Write-ahead immutable outbox**: `e2ee_outbox` stores the fully `sealed_bytes` of each pack *before* any upload attempt. Retries therefore re-upload the same ciphertext instead of re-sealing, which eliminates `(key, nonce)` reuse across retry paths — `pack_id` is freshly CSPRNG-minted per seal (`PACK_ID_LEN = 16`, `XNONCE_LEN = 24`) and never reused.
- **`LPK1` chunked event packs**: magic `LPK1`, 72-byte header (`LPK1_HEADER_LEN = 72`), 78-byte chunk AAD (`b"LPK1-AAD"` prefix), 64 KiB plaintext chunks (`LPK1_CHUNK_PLAINTEXT_LEN = 65 536`) with `+16`-byte AEAD tags, ≤4096 chunks, ≤8 MiB uncompressed / `+64 KiB` compressed. Optional deflate is flagged in the header (`LPK1_FLAG_DEFLATE`) and the inflated size is re-checked against the declared cap.
- **`LBLOB1` framed blobs**: magic `LBL1`, 84-byte header (`LBLOB1_HEADER_LEN = 84`), 77-byte frame AAD (`b"LBL1-AAD"` prefix), 256 KiB plaintext frames (`LBLOB1_FRAME_PLAINTEXT_LEN = 262 144`), ≤200 MiB plaintext. The remote object key is an **opaque** `blob_path_hmac = HMAC-SHA256(k_path_hmac, b"blob:" ‖ plaintext_sha256)` — the storage provider learns neither file names nor content hashes. Peer paths use the same construction (`b"peer:" ‖ peer_id`).
- **Signed heads & directory enumeration**: `build_peer_head_manifest` / `verify_peer_head_manifest` sign a `PeerHeadManifest` with `k_head_mac` (constant-time compare) so a malicious or stale store cannot roll a peer's head backwards silently. Discovery works by enumerating `peers/<peer_hmac_hex>/packs/` entries, not by trusting a client-provided list, which also lets a forked peer's same-`pack_seq` objects be enumerated rather than overwritten.
- **Fork detection & echo suppression**: `e2ee_config.store_epoch` identifies the store generation; a change rotates `local_peer_id` automatically (`ensure_epoch_and_local_peer`), so a wiped/recreated remote store forks cleanly instead of corrupting cursors. `e2ee_processed_packs (peer_hmac_hex, pack_seq, pack_id_hex)` suppresses echo re-application of packs this peer authored or already applied; `e2ee_synced_blobs` avoids re-pushing already-uploaded `LBLOB1` objects.
- Backends are `web_dav`, `s3` and an in-memory test backend behind `build_object_store_backend`; private endpoints require explicit opt-in, and a per-tenant async mutex serializes `sync_now` per vault.

## 8. M3 & M4 Projection vs Operational Table Split

`rebuild_projections()` deletes and replays the projection set from `domain_events` only, then prunes orphaned `source_fetch_states` and orphaned `retrieval_spans` of deleted documents. Anything an offline peer, cache, index or the crypto layer must not re-derive from the event stream is **retained**.

| Rebuilt from `domain_events` (projection) | Retained across `rebuild_projections()` (operational) |
| :--- | :--- |
| `sources`, `subscriptions`, `documents`, `document_states`, `document_coordinates`, `document_view_overrides`, `annotations`, `source_capture_rules`, `filter_rules`, `deleted_tombstones`, `documents_fts` | `source_fetch_states`, `sync_peers` |
| `library_document_meta`, `document_chapters`, `document_chapter_parts` | `blob_objects`, `blob_upload_sessions` |
| `vocab_cards`, `vocab_reviews` | `translation_blocks`, `translation_jobs`, `translation_providers`, `translation_provider_runtime`, `dictionary_entries` |
| `document_extracted_contents`, `document_library_promotions` | `e2ee_config`, `e2ee_peers`, `e2ee_processed_packs`, `e2ee_outbox`, `e2ee_synced_blobs` |
| `knowledge_entities`, `knowledge_edges` | `retrieval_spans`, `spans_fts`, `chapter_anchor_refs`, `chapter_fragment_offsets`, `retrieval_index_state`, `fence_settings`, `fence_watermarks` |
| `synthesis_notes`, `synthesis_note_anchors` | `agent_threads`, `agent_messages`, `agent_proposals`, `ai_providers`, `ai_provider_runtime`, `ai_egress_grants`, `ai_egress_log` |
| (no projection counterpart) | `daily_digests`, `cluster_runs`, `topic_clusters`, `entity_mentions`, `export_targets`, `export_state`, `plugin_manifests`, `plugin_grants`, `plugin_capability_audit`, `local_plugin_trust_roots`, `plugin_registry_watermarks` |

Rationale: CAS bytes, HTTP validators, upload cursors, provider credentials/backoff, the translation cache, the E2EE vault/outbox, the retrieval/fence index, agent conversations, egress grants, digests, export ledgers, plugin capability audit, local trust-root tombstones and registry sequence watermarks are **not** functions of the event log — replaying them would either be impossible (sealed outbox bytes, nonce discipline, materialized spans) or would silently discard state the network already observed. Everything the user can observe as reading state, chapter text, annotations (`origin_*` + `revision_id`), vocabulary progress, knowledge-graph curation or a synthesis note *is* a function of the event log and stays 100% deterministically rebuildable (`projection_schema_version = 5` auto-rebuilds upgraded stores with M5 commutative annotation columns).

## 9. M4 Pillar 1 — Hard Spoiler-Fence Reading Agent

Everything the agent may *read* comes from one revision-bound window; everything it may *say* is re-checked against that same window before a single byte leaves the process.

### 9.1 `FencedStoreView` and the Φ(C) window

`crates/lumi-core/src/agent/raw_access.rs` is the **only** module allowed to hold `&UserStore` / `rusqlite::Connection`; it exposes `FencedStoreView<'a>` (private field) and `assemble_reading_context`, so every prompt, summary, digest and plugin call is assembled from an already-fenced context instead of ad-hoc SQL.

- **Revision-bound `ReadingCursor`**: `ReadingCursor.revision_id` is client-originated and **never** server-populated. For a multi-chapter `library_item` (`library_document_meta` present), local `commit_events` rejects a missing `revision_id` with `ErrorCode::ValidationFailed` (400) and a stale one with `ErrorCode::Conflict` (409, client reloads) — a browser tab opened before a 70 → 35 chapter re-import can never stamp the new revision onto old chapter numbering. Legacy M3 `None` cursors (persisted rows and remote sync/E2EE events) are accepted only while `(cursor_hlc, cursor_event_id) >= (meta.updated_hlc, meta.updated_event_id)`.
- **`FenceAnchor::resolve` fails closed per whole document**: `ensure_document_index_fresh` synchronously materializes `retrieval_spans`, `spans_fts`, `chapter_anchor_refs` and `chapter_fragment_offsets` for the active `revision_id`, then any invalid cursor / revision / chapter (nonlinear, unmaterialized, out of range) / `(block_index, sentence_index)` collapses the window to `zero_visible` — `anchor_enabled = false`, `cursor_chapter = 0`, `cursor_char_limit = 0`, `ref_footnote_chapters = []`, i.e. **0 chapters visible** rather than "best effort".
- **Φ(C) block-clamped sentence slicing**: the visible prefix ends at the cursor sentence, clamped inside its block, so no unread intra-chapter suffix is ever addressable. All span and citation `char_end` offsets are strictly exclusive (`reanchor_quote_exclusive`).
- **1-hop `Ref(C)` footnotes**: only nonlinear chapters reachable from `chapter_anchor_refs` by an anchor strictly before `c*` (or inside `c*` at `anchor_char_offset < Φ(C)`) enter the window — monotonic, with no footnote-to-footnote chains.
- **Intra-chapter TOC gating**: `TocEntry`s in `c*` are hidden when their `block_index` offset or resolved `#fragment` offset is `>= Φ(C)`; an unresolvable `#fragment` is hidden, never guessed.
- **Out-of-fence user data is omitted entirely**: annotations and book-linked `VocabCard`s (including `word`, `normalized_lemma`, `context_sentence`) beyond the fence never appear in any context, summary, digest or export.
- **Cross-document caps**: `DailyDigest` (≤20 unread stream items, ≤10 books, ≤30 in-fence due cards, ≤240 spans / 64 KiB) and extraction/clustering (≤50 docs, ≤1,000 spans / 256 KiB, ≤2,000 entities).

### 9.2 Prompt wrapping, buffered delivery & `OutputFenceGuard`

- **`<source trusted="false">` isolation**: external spans, titles and entities are stripped of control/zero-width/bidi scalars, screened for NFKC-folded forged tags (`＜／source＞`, `<system>`, `<reading_cursor>`) and injection phrases (`injection_flagged="true"`), XML-escaped (`& < > " '`), then wrapped in `<source trusted="false" doc_id="…" coord="c:b:s">…</source>`, so the model never sees an unescaped delimiter it could be tricked into closing.
- **Buffer-then-deliver**: the full response is buffered and must pass `OutputFenceGuard` **and** `verify_citations` before persistence and before any byte reaches HTTP, IPC or CLI; a hit returns `ErrorCode::SpoilerFenceViolation` (422) with zero leaked bytes.
- **Two-tier, high-specificity guard**: with `V = VisibleText(C) ∪ UserQuery(q)` subtracted from *both* tiers, Tier 1 flags whole-token distinctive unread entities (Latin TitleCase/ALLCAPS/mixed alphanumeric-hyphen; CJK `HiddenTitles`, `《…》`/`「…」`/`『…』`, attribution prefixes such as `凶手是`/`真凶是`) and Tier 2 flags verbatim unread phrase shingles (6-token, or 4-token-with-one-non-common Latin windows; 8-CJK-character windows). `COMMON_ENGLISH_LEXICON` (~2,000) and `COMMON_CJK_LEXICON` (~1,500) suppress ordinary vocabulary, and canary detection requires an ASCII letter **and** a digit **and** a hyphen, so `mother-in-law`, `self-confidence` and `2024-01-01` never trip while `LUMI-CANARY-7Q4XK2M9ZP4T` does.
- **Citations**: answers carry `[doc_id#c:b:s]` citations that `verify_citations` resolves back through the same fence, so an unsupported claim fails the gate instead of shipping.

### 9.3 Engines

- **`LocalDeterministic` (default, zero network)**: on-device `TF-IDF + TextRank` extractive summarization over in-fence spans only, with zero pre-training priors.
- **BYOK / local Ollama (opt-in)**: `ai_egress_grants` must explicitly grant the purpose; every call is `redirect::Policy::none()` under `SsrfGuard` (private endpoints only for an explicitly opted-in Ollama), keys live in `SecretVault`, and errors are key-redacted. Cloud models' pre-training knowledge of famous public-domain books is mitigated by system refusal directives plus the same buffered `OutputFenceGuard`.
- **Static enforcement**: `pnpm lint:agent-fence` (`scripts/check_agent_fence.mjs`) fails the build if `agent/**`, `synthesis/**` or `plugin/**` outside `agent/raw_access.rs` touches `UserStore`, `rusqlite`, `Connection`, `Transaction`, `.conn`, `with_connection`, `with_immediate_tx`, `documents_fts`, `document_chapters`, `document_chapter_parts`, `document_extracted_contents`, `library_document_meta`, `toc_json`, `translation_blocks`, `retrieval_spans`, `spans_fts`, `chapter_anchor_refs`, `chapter_fragment_offsets`, `annotations`, `vocab_cards`, `FROM documents`, `plain_text`, `content_html`, `quote_text`, `note_text` or `context_sentence`.

## 10. M4 Pillar 2 — Event-Sourced Knowledge Synthesis, Daily Digests & Obsidian Export

### 10.1 Content-addressed knowledge graph

- `KnowledgeEntity` ids are content-addressed (`ke_<uuidv8>` from `deterministic_knowledge_entity_id(kind, name_norm)`) and `KnowledgeEdge` ids from `deterministic_knowledge_edge_id(relation, canonical_from, canonical_to)`, so two peers that observe the same entity converge on one row instead of duplicating it; local origination also requires `name_norm == normalize_entity_name(canonical_name)`.
- **Stateless validation on every write** (`validate_command_stateless_and_actor`): non-empty ids, `strength_milli <= 1000`, `from != to`, finite FSRS floats, deterministic ids re-derived from the stored bytes, ≤256 KiB per command.
- **Per-actor matrix**: `User` / `Sync` may issue any valid command; `Scheduler` is limited to ingest/library/view-mode plus cursor-free `SetDocumentState`; `Agent` may **only** `UpsertKnowledgeEntity` / `UpsertKnowledgeEdge`, and on `apply_event` it only fills an empty `description` and merges aliases so user-curated text is never clobbered — every UI/API confirmation commits as `EventActor::User`; `Plugin` is `Forbidden` for all commands.
- **Forward tolerance on sync**: a remote event carrying an unknown future actor (or `DomainCommand::Unknown`) is stored inertly in `domain_events` without escalating to `User` and without projection mutation, so an older peer never permanently forks the log.
- **Tombstone gating & atomic merge**: `UpsertKnowledgeEntity` / `UpsertKnowledgeEdge` / `SaveSynthesisNote` are gated on `deleted_tombstones` by `(hlc_ts, event_id)` and clear superseded tombstones, so a stale concurrent upsert cannot resurrect a merged `old_id`; read-time graph and export queries additionally join against `knowledge_entities` so a peer's dangling edges are filtered out. `merge_knowledge_entity` emits one atomic `EventActor::User` batch (upsert survivor → re-point edges/notes → delete `old_id`).

### 10.2 Scheduled citation-linked daily digests

`daily_digests` snapshots are produced by the same 24/7 scheduler that polls feeds, over a per-tenant `FencedStoreView` window: ≤20 unread stream items, ≤10 books and ≤30 in-fence due vocabulary cards (≤240 spans / 64 KiB), each item carrying its `[doc_id#c:b:s]` citation. Digest generation is read-only with respect to domain state — it never marks anything read, never advances a `ReadingCursor` and never writes `domain_events`.

### 10.3 Idempotent managed-block Obsidian / Markdown export

`POST /api/v1/synthesis/export` (single note) and `POST /api/v1/synthesis/export-zip` (whole vault) render Markdown with YAML frontmatter merged from user properties, and write only inside `<!-- LUMI:MANAGED:BEGIN sha256=… -->` … `<!-- LUMI:MANAGED:END -->` managed blocks, so a re-export replaces exactly the Lumi-owned region and preserves hand-written user sections. `export_state` records the managed-block `sha256` per `(target, note)`, filenames are Windows-sanitized, and every exported span is re-checked against the fence (per-document cloud egress filtering) before it is written.

## 11. M4 Pillar 3 & 4 — Zero-Privilege Plugin Sandbox & Carry-Over Hardening

### 11.1 `PluginManifestV1` — `Domains / Contributions / Services`

`plugin_id` matches `^[a-z0-9]([a-z0-9_-]{0,62})$` and is **dot-free** (no path or namespace traversal), and a manifest declares exactly three surfaces — `Domains` (which document/reading domains it may observe), `Contributions` (declarative UI/agent surfaces it adds) and `Services` (declarative operations it offers) — with `capabilities: []` as the **zero-privilege default**. Installed manifests live in the operational `plugin_manifests` table; M4 ships no bytecode, no ambient filesystem and no ambient network.

### 11.2 `CapabilityBroker`

- Every capability call is brokered over `&FencedStoreView<'_>`, so a plugin observes the same spoiler-fenced window as the agent — never `documents_fts`, never unread text.
- Secrets are namespaced `plugin/<plugin_id>/secret/<secret_key>` in `SecretVault` and are unreadable across plugins.
- `NetworkFetchAllowlisted` runs per-request `PublicOnly` zero-redirect fetches; `LlmInvoke` requires an `ai_egress_grants` row and its output passes the buffered `OutputFenceGuard`.
- Ungranted capabilities return `ErrorCode::Forbidden` (403) by default, and every `allow` / `deny` decision is appended to `plugin_capability_audit` with a FIFO cap of `≤5,000` per plugin, so audit writes can neither deadlock nor grow unbounded.

### 11.3 M3 carry-over hardening

| Area | Fix |
| :--- | :--- |
| E2EE deep history | `own_candidates` max `pack_seq` is pre-scanned before the `MAX_PACKS_PER_PEER_PER_SYNC (1,024)` break and fed into `next_outbox_pack_seq`; `e2ee_processed_packs` is transferred atomically *before* `head.json`-covered `e2ee_outbox` rows are pruned |
| Tenant resource pressure | `lumid` per-tenant semaphores (`heavy_parse_semaphore = 2`, `blob_stream_semaphore = 4`) ahead of the global (`4` / `16`), `5s` acquire timeout → `429 RateLimited`, `15s` chunk read timeout and a `120s` total blob stream lease |
| Auth rate limiting | `into_make_service_with_connect_info::<SocketAddr>()` plus `LUMID_TRUSTED_PROXIES`-gated `X-Forwarded-For`, IPv4 `/32` & IPv6 `/64` `client_bucket_key`, a fixed `[Mutex<TokenBucket>; 4096]` striped array hashed with a per-boot secret applied before `argon2_semaphore` on **all four** unauthenticated routes (`setup`, `login`, `activate`, `register`), and an authenticated `[Mutex<TokenBucket>; 1024]` per-user bucket on the three passphrase routes |
| Invite / registration TOCTOU | `activate_invite` and `register_public` keep the pre-Argon2 read check purely as a DoS fast-reject and re-verify inside the post-hash `BEGIN IMMEDIATE` write transaction (`UPDATE … WHERE used_by IS NULL AND expires_at > ?2` requiring `rows_affected == 1`), so a concurrent redeem during hashing cannot double-spend an invite |
| Privilege regression | a real-`build_router` test (no `backend_override`) asserts Admin → Member demotion returns `403 Forbidden` on `/e2ee/unlock`, `/e2ee/rotate-passphrase` and `/e2ee/sync` |

## 12. M5 (v3.0.0 GA) — Signed Plugin Ecosystem, `wasmi` Sandbox, MCP Server, Hot Backup & Hardening

### 12.1 Pillar 1 — Ed25519 Signed Plugin Packages, Tombstone Trust Roots & Freshness-Bound Registry

- **Raw-byte manifest & bytecode signing (`PluginPackageV1`)**: `crates/lumi-core/src/plugin/signing.rs` authenticates exact `manifest_raw_json` (`≤64 KiB`), `manifest_sha256`, optional `entry_sha256` (`Some(64-hex)` for `Wasm32`, `None` for `Declarative`; Base64 decoded strictly within `≤4 MiB` and validated via `wasmi::Module::new` under `EnforcedLimits::strict()`), and envelope metadata over domain-separated big-endian preimage `b"lumi:plugin-pkg:v1\0" ‖ …` using `ed25519-dalek` `VerifyingKey::verify_strict` (rejecting weak or non-canonical curve encodings with `y >= 2^255 - 19`).
- **Reserved IDs & SemVer governance**: `validate_plugin_id` rejects reserved HTTP route tokens `"trust-roots"`, `"audit"`, `"registry"`, and `"packages"`. `manifest.version` must parse via `semver::Version::parse`; downgrades fail with `ErrorCode::Conflict` unless `allow_downgrade = true` (which resets `enabled = false` and clears all grants), and cross-publisher changes fail with `ErrorCode::Conflict` unless `allow_publisher_change = true` (which synchronously erases `plugin/<id>/secret/` from `SecretVault`).
- **Unsigned developer opt-in boundary**: `allow_unsigned_dev = true` is restricted strictly to `RuntimeHabitat::DesktopLocal` or `UserRole::Admin`; `Server` + `Member` requests without a trusted Ed25519 signature return `ErrorCode::Forbidden`.
- **Fingerprint-pinned trust roots & permanent revocation tombstones**: Both `server_plugin_trust_roots` (`control.sqlite`, Admin-managed on `lumid`) and `local_plugin_trust_roots` (`lumi.sqlite`, `DesktopLocal`) enforce `UNIQUE(key_id)` and `UNIQUE(fingerprint_sha256)`. Revocation stamps `revoked_at = COALESCE(revoked_at, now_ms())` and **never deletes** the tombstone row; re-registering an existing `key_id` or a previously revoked `fingerprint_sha256` under a new `key_id` fails with `ErrorCode::Conflict`. Every `evaluate_plugin_with_policy` call verifies an active matching `(publisher_key_id, publisher_pubkey_fingerprint)` pair; mismatch immediately disables the plugin, clears `plugin_grants`, wipes `plugin/<id>/secret/`, appends `publisher_trust_root_revoked` to `plugin_capability_audit`, and returns `ErrorCode::Forbidden` (supplemented by `reconcile_revoked_trust_roots` on tenant open).
- **Freshness-bound signed registry (`PluginRegistryIndexV1`)**: Signed over `b"lumi:plugin-registry:v1\0" ‖ sequence ‖ issued_at ‖ expires_at ‖ …`. `fetch_verified_plugin_registry` and `install_plugin_from_registry` enforce public `https://` only under `AllowlistPolicy::PublicOnly`, `.no_proxy()`, `redirect::Policy::none()`, `DnsIpPolicy::PublicOnly`, streaming byte caps (`≤2 MiB` index, `≤6 MiB` package JSON, `≤4 MiB` `.wasm`), `now_ms() <= expires_at`, and monotonic `plugin_registry_watermarks` per `(registry_url, publisher_key_id)` (rejecting sequence rollbacks with `ErrorCode::Conflict`).

### 12.2 Pillar 2 — `wasmi` Zero-JIT Fuel- & Memory-Bounded `wasm32` Sandbox Host

- **Interpreted, off-worker execution (`crates/lumi-core/src/plugin/wasm_host.rs`)**: `wasmi 0.40.0` runs zero-JIT eager interpretation with `consume_fuel(true)`, `ignore_custom_sections(true)`, `StackLimits::new(1024, 16 * 1024, 128)`, and `EnforcedLimits::strict()`. A 32-entry `WasmModuleCache` is keyed by `entry_sha256` (re-verified against stored bytecode before run), behind per-store (`2`) and global (`8`) concurrency semaphores (`5s` acquire timeout → `RateLimited`). `TypedFunc::call` executes on `tokio::task::spawn_blocking`, communicating host calls over a bounded `(mpsc::Sender, oneshot::Receiver)` channel to the outer async `CapabilityBroker<'_>` so Tokio workers never block.
- **Closed ABI & strict resource quotas**: Modules may import **only** `lumi_host::host_call(i32, i32) -> i32` and `lumi_host::read_response(i32, i32) -> i32` (all WASI / foreign imports fail validation) and must export `memory`, `lumi_alloc(i32) -> i32`, and `lumi_eval(i32, i32) -> i64` (`(ptr << 32) | len`). Per-call caps: `16 MiB` linear memory (`trap_on_grow_failure(false)` returns `-1` cleanly), `DEFAULT_WASM_FUEL = 5_000_000` (clamped `10_000..=25_000_000`), `5_000 ms` wall-clock deadline, and `MAX_HOST_CALLS_PER_INVOCATION = 32`. All four pointer boundaries (`host_call`, `read_response`, `lumi_alloc` return, `lumi_eval` return) pass `checked_wasm_slice_range` (`ErrorCode::ValidationFailed` + `wasm_memory_oob` audit).
- **Taint-tracked egress isolation & per-plugin spoiler circuit breaker**: Calling `read_fenced_context`, `read_annotations`, `read_vocab_cards` (which also sets `tainted_requires_all_scope` when reading unscoped due cards), or `llm_invoke` taints the invocation (`TaintedContext`). Any subsequent `network_fetch_allowlisted` is denied (`ErrorCode::Forbidden`, `tainted_egress_blocked`, logged to `ai_egress_log`) unless `ai_egress_grants` authorizes `provider_id = "plugin:<plugin_id>"` for every tainted scope. Both host calls and final rendered output scan through `OutputFenceGuard` with `trusted_user_query = None` (fail-stop channel close on spoiler hit). Recording `>= 3` `spoiler_fence_violation` denials within 10 minutes automatically trips the circuit breaker (`enabled = false`, grants cleared, audit `spoiler_circuit_breaker_tripped`).
- **Residual risk note**: An untainted pre-read `network_fetch_allowlisted` cannot leak fenced data, and post-read network calls require explicit `"plugin:<id>"` egress consent while caller-visible abort observations are capped at 3 attempts by the circuit breaker before human review is required to re-enable the plugin.

### 12.3 Pillar 3 — Dual-Transport Spoiler-Fenced MCP Server & Embedded `SKILL.md`

- **Single engine, two transports (`crates/lumi-core/src/mcp/`)**: `POST /api/v1/mcp` (`≤512 KiB` body, authenticated **exclusively** via `Authorization: Bearer lumi_mcp_<48hex>` with zero Cookie acceptance and per-token rate limiting) and `lumi mcp serve --db <path> [--vault <path>] [--read-only]` (bounded `1 MiB` newline-delimited `stdio` reader draining oversized lines to `-32600` without OOM; pure JSON-RPC on stdout). JSON-RPC batch arrays `[...]` are rejected with `-32600`; notifications (e.g. `notifications/initialized`) emit no frame.
- **Scoped MCP PATs (`control.sqlite::mcp_access_tokens`)**: CSPRNG `lumi_mcp_<48hex>`, SHA-256 hash stored only (plaintext never written to DB or audit logs), `scope ∈ {read_fenced_only, read_and_propose}`, mandatory `1..=365` day TTL (default `90`), `60s` `last_used_at` write throttling, owner-scoped revocation, `/api/v1/auth/mcp-tokens/revoke-all`, and automatic revocation on user role change or deletion.
- **Self-contained `ScopedFencedView<'a>` & 9 fenced tools**: `crates/lumi-core/src/agent/scoped_view.rs` exposes high-level methods with strictly private fields (zero `Deref`, zero `inner()`). Under `ReadFencedOnly`, providers are checked by `provider.kind == AiProviderKind::LocalDeterministic` (never ID string alone), zero DB writes occur (`agent_threads`, `agent_proposals`, and digest generation blocked), and `lumi_submit_proposal` returns `Forbidden`. Every MCP tool passes `trusted_user_query = None` (zero prompt-stuffing exemption), enforces `"mcp_external"` `ai_egress_grants` (`Document > Source > Folder > All`), and logs to `ai_egress_log`. The 9 tools are `lumi_query_stream`, `lumi_get_fenced_context`, `lumi_summarize_fenced`, `lumi_build_cards_fenced`, `lumi_ask_fenced`, `lumi_get_knowledge_graph`, `lumi_submit_proposal`, `lumi_get_daily_digest`, and `lumi_list_due_vocab`.
- **Overwrite-safe proposals & atomic CAS confirm**: `ProposedDomainCommand` omits client-chosen primary keys on `ProposeAnnotation`, `ProposeVocabCard` (always initialized as `VocabCardState::New` with zero FSRS override), and `ProposeSynthesisNote`; server mints fresh `Uuid::now_v7()` IDs on confirmation. Proposals record `proposer_kind` (`synthesis | plugin | mcp`) and `proposer_id` (capped at `50` pending per proposer and `200` global) and confirm atomically inside one `BEGIN IMMEDIATE` transaction via compare-and-set on `POST /api/v1/synthesis/proposals/{id}/confirm`.
- **Resources, prompts & static fence lint**: Exposes `lumi://skill` (embedded `LUMI_MCP_SKILL_MD`, zero extra `.md` file on disk), `lumi://digest/latest`, `lumi://graph/snapshot`, `lumi://vocab/due`, plus prompts `spoiler_safe_companion` and `daily_stream_synthesis`. `scripts/check_agent_fence.mjs` uses a fail-closed Rust lexer across `agent/**`, `synthesis/**`, `plugin/**`, and `mcp/**` to enforce zero raw SQL/store access and block `FencedStoreView`, `AiProviderService`, `synthesis::`, and write mutators inside `mcp/**`.

### 12.4 Pillar 4 — Mobile/Touch UX, Code Splitting, Online Hot Backup & Release Pipelines

- **Web & Tauri 2 delivery**: Dynamic `React.lazy` + `<Suspense>` + Vite `manualChunks` keep all emitted Web bundles `< 500 kB`. Responsive styling adds safe-area insets, a `<= 900px` mobile bottom-nav 3-pane switcher, `>= 44px` touch targets, proposal diff/command preview UI, WASM/trust-root/registry/fuel controls in `PluginSandboxModal`, and scoped MCP PAT + `SKILL.md` export in `McpSettingsModal`. `apps/desktop/src-tauri` exposes `#[cfg_attr(mobile, tauri::mobile_entry_point)] pub fn run()`.
- **Non-blocking online hot backup (`crates/lumi-core/src/backup.rs`)**: Holds `CasBlobStore::gc_shared_guard()` across a separate read-only SQLite connection's `VACUUM INTO` snapshot and streaming CAS blob copies (`blobs/<aa>/<sha256>`), writing `backup-manifest.json` (`format_version = 1`, `SecretVault` intentionally excluded). `verify_backup` validates manifest bounds and streams `lumi.sqlite` SHA-256 **before** opening SQLite read-only with `SQLITE_DBCONFIG_DEFENSIVE`, `SQLITE_DBCONFIG_TRUSTED_SCHEMA = false`, `PRAGMA trusted_schema = OFF`, `PRAGMA query_only = ON`, asserts zero triggers and zero views in `sqlite_schema`, runs `PRAGMA integrity_check`, cross-checks metadata & blob references, and validates canonical 64-hex digests against symlink/path-traversal attacks.
- **Least-privilege CI & multi-platform signed releases**: `.github/workflows/{ci.yml,release.yml}` isolate read-only build jobs from signing secrets and restrict publishing credentials (`contents: write`, `id-token: write`, `attestations: write`) to the dedicated `sign-and-publish` job.

### 12.5 Pillar 5 — M4 Gate 2 Hardening Closure

| Item | Architecture Guarantee |
| :--- | :--- |
| **5.1 Lossless unknown `EventActor`** | `EventActor::Unknown(String)` serializes/deserializes seamlessly across sync and E2EE `LPK1` packs (`(string & {})` TS union). Valid `1..=64` ASCII `[A-Za-z0-9_.:-]` unknown actor strings persist verbatim in `domain_events.actor`; oversized/control-char actors normalize safely to inert `"unknown"` without aborting sync batches. `rebuild_projections()` re-checks `actor_allows` for known restricted actors |
| **5.2 Vault prefix erasure** | `SecretVault::remove_prefix` synchronously wipes `plugin/<plugin_id>/secret/` on `uninstall_plugin`, publisher change, and trust-root revocation without disturbing sibling prefixes (`plugin/<plugin_id>_ext/secret/`) or `ai.provider.*` |
| **5.3 Commutative `Annotation.revision_id`** | `annotations` persists LWW `origin_*` columns (`origin_revision_id`, `origin_start_*`, `origin_end_*`). `reproject_document_chapter_annotations` recomputes projected `(start_block, start_sentence, end_block, end_sentence, revision_id)` purely via `reanchor_quote_nearest_exclusive` on every chapter insert/update/delete, including `ImportLibraryDocument` revision switches and `total_chapters` shrinks (reverting unmatched/shrunk annotations strictly to origin across all event arrival permutations and `rebuild_projections()`) |
| **5.4 Tri-mode DNS, proxy IP & CJK split-reassembly** | `SsrfSafeDnsResolver` supports `DnsIpPolicy::{PublicOnly, NonPublicOnly, PermitPrivateAndPublicNonMetadata}` — ungranted `Ollama` connects under `NonPublicOnly` (blocking public IPs and DNS rebinding without an egress grant), and `CapabilityBroker::invoke_llm` rejects public-IP `Ollama` literals with `ErrorCode::Forbidden` (`egress_grant_required`). `lumid` canonicalizes `X-Real-Ip` behind `LUMID_TRUSTED_PROXIES`, hardens Cookie CSRF when `Origin` is absent, and `OutputFenceGuard::scan_cjk` catches pure 8-character CJK shingles split across adjacent cited statements even with zero Tier-1 hits |
