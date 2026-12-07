# Architecture (LumiRSS v3)

> Authoritative SSOT for how LumiRSS v3 works today. Future milestones live in [roadmap.md](roadmap.md).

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
                         └─────────────────────────────────────┘
                                           ▲
                         ┌─────────────────┴───────────────────┐
                         │      crates/lumi-cli (headless)      │
                         │  discover · preview-capture · rules  │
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

## 2. Data & Isolation Model

| Store | Schema Kind | Ownership |
| :--- | :--- | :--- |
| `<data_dir>/control.sqlite` (`lumid` only) | `"control"` | `users` (Argon2id), `sessions` (SHA-256), `invites` (one-time SHA-256), `instance_settings`, `audit_log` |
| `<data_dir>/users/<uid>/lumi.sqlite` (`lumid`) or `<app_data>/lumi.sqlite` (Desktop) | `"user"` | See projection vs operational tables below |
| `secrets.json` (`0600`) | File vault (`SecretVault`) | Desktop Bearer `session_token` for remote `lumid`; upstream/AI secrets — **strictly excluded** from SQLite & `domain_events` |

### `"user"` (`lumi.sqlite`) tables

**Deterministic domain projections** (100% rebuildable via `rebuild_projections()` from `domain_events` only):

`sources`, `subscriptions`, `documents`, `document_states`, `document_coordinates`, `document_view_overrides`, `annotations`, `source_capture_rules`, `filter_rules`, `deleted_tombstones`, `documents_fts`

`source_capture_rules` and `document_view_overrides` intentionally carry **no foreign keys** to `sources` / `documents` so out-of-order multi-peer sync and tombstone replay tolerate missing parent rows without aborting `apply_event`.

**Operational watermarks** (no foreign-key cascade; **retained** across projection rebuilds so conditional HTTP state and sync cursors are not replayed into the event stream):

| Table | Purpose |
| :--- | :--- |
| `source_fetch_states` | Per-source `etag`, `last_modified`, `effective_url`, `backoff_until`, `consecutive_failures`, `next_poll_at` |
| `sync_peers` | Remote `store_epoch`, push/pull cursors for multi-peer delta sync |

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