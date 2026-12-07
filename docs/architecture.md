# Architecture (LumiRSS v3)

> Authoritative SSOT for how LumiRSS v3 works today. Future milestones live in [roadmap.md](roadmap.md).

## 1. Dual-Habitat Core Topology

```text
                ┌──────────────────────────────────────────────────────┐
                │            apps/web (React 19 + @lumi/ui)            │
                │      SidebarPane · FastStreamPane · CalmReaderPane   │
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
                         │  • FeedParser (RSS 2.0/1.0 · Atom   │
                         │    1.0 · JSON Feed 1.x)             │
                         │  • Readability + Coordinate Re-Anchor │
                         │  • OpmlService (import/export)      │
                         │  • IngestionCoordinator (Singleflight)│
                         │  • DesktopSyncCoordinator           │
                         │  • Chapter/Block/Sentence Offsets   │
                         │  • FTS5 trigram + LIKE Fallback     │
                         │  • SsrfGuard + 0600 SecretVault     │
                         └─────────────────────────────────────┘
```

`lumid` runs a round-robin 24/7 scheduler across tenants; `apps/desktop` uses the **same** ingestion and sync pipeline locally (offline) or against a remote `lumid` instance. Shells never duplicate fetch/parse/ingest logic.

**REST & IPC surface (ingestion)**: `POST /api/v1/sources/subscribe`, `POST /api/v1/sources/refresh`, `POST /api/v1/documents/extract`, `GET /api/v1/opml/export`, `POST /api/v1/opml/import` — each mirrored by equivalent Tauri IPC commands for Desktop.

## 2. Data & Isolation Model

| Store | Schema Kind | Ownership |
| :--- | :--- | :--- |
| `<data_dir>/control.sqlite` (`lumid` only) | `"control"` | `users` (Argon2id), `sessions` (SHA-256), `invites` (one-time SHA-256), `instance_settings`, `audit_log` |
| `<data_dir>/users/<uid>/lumi.sqlite` (`lumid`) or `<app_data>/lumi.sqlite` (Desktop) | `"user"` | See projection vs operational tables below |
| `secrets.json` (`0600`) | File vault (`SecretVault`) | Desktop Bearer `session_token` for remote `lumid`; upstream/AI secrets — **strictly excluded** from SQLite & `domain_events` |

### `"user"` (`lumi.sqlite`) tables

**Deterministic domain projections** (100% rebuildable via `rebuild_projections()` from `domain_events` only):

`sources`, `subscriptions`, `documents`, `document_states`, `document_coordinates`, `annotations`, `deleted_tombstones`, `documents_fts`

**Operational watermarks** (no foreign-key cascade; **retained** across projection rebuilds so conditional HTTP state and sync cursors are not replayed into the event stream):

| Table | Purpose |
| :--- | :--- |
| `source_fetch_states` | Per-source `etag`, `last_modified`, `effective_url`, `backoff_until`, `consecutive_failures`, `next_poll_at` |
| `sync_peers` | Remote `store_epoch`, push/pull cursors for multi-peer delta sync |

`sources` (feed/site metadata) and `subscriptions` (folder, `view_mode`, mute/pause) remain strictly decoupled.

## 3. Event-Sourced Projections, Readability & Multi-Peer Sync

- Every domain mutation enters `UserStore::commit_events(actor, commands)` inside a single `BEGIN IMMEDIATE` transaction, appending `DomainEvent` rows (`seq`, `event_id`, monotonic `hlc_ts`, `actor`, `command_json`, optional `origin_peer`) and immediately updating read projections.
- **HLC LWW**: Field- and entity-level last-writer-wins using hybrid logical clocks; `deleted_tombstones` converges deletes. `domain_events.origin_peer` records the originating sync peer and suppresses echo re-application. Each event applies under a `SAVEPOINT` for isolation; remote HLC timestamps more than five minutes in the future are clamped (`effective_hlc <= now + 5 min`) so skewed peer clocks cannot poison future writes.
- **Feed vs extracted content**: `IngestDocument` is idempotent on `feed_content_hash` with deterministic UUIDv8 `event_id`. `AttachExtractedContent` upgrades body via Readability and sets `has_extracted_content = 1` so later feed poll cycles cannot overwrite full text with summaries.
- **Deterministic plain-text coordinates**: Before events, `normalize_plain_text` runs (preserving `U+200D` ZWJ / `U+200C` ZWNJ). Rust `chars()` and frontend `Array.from(plainText)` share **Unicode scalar value** code-point offsets. On full-text upgrade, `coordinates::build_coordinates` recomputes offsets and **re-anchors** existing annotations by matching `quote_text`.
- Reading cursor merges by `progress_observed_at` (last-observed clock wins; supports forward reading and intentional backward page turns).

### Live ingestion, 24/7 scheduler & desktop delta sync

| Mechanism | Behavior |
| :--- | :--- |
| Conditional GET | `If-None-Match` / `If-Modified-Since` → `304` short-circuit (zero parse) |
| Backoff | `Retry-After` honored; exponential backoff with ±20% jitter |
| Concurrency | Per-host then global semaphores (avoid head-of-line blocking) |
| Singleflight | `(scope_id, source_id)` RAII guard prevents re-entrant poll of the same source |
| `lumid` scheduler | Cross-tenant round-robin 24/7 poll loop |
| Desktop sync | Byte-bounded pages (≤900 KiB), multi-page catch-up after disconnect; fetch leadership can move between desktop and server |

## 4. Security Boundaries

- **CSRF & Session Security**: `lumid` accepts `Authorization: Bearer` or `HttpOnly; SameSite=Lax` session cookies, verifying `Origin == Host` on mutating cookie requests. First-run `/api/v1/auth/setup` atomically locks once the first admin exists.
- **SSRF Defense** (`SafeHttpFetcher`):
  - Non-blocking `validate_url_syntax` plus connection-time fail-closed `SsrfSafeDnsResolver` (closes DNS-rebinding TOCTOU).
  - Blocks IPv4 private/loopback/metadata/CGNAT and IPv6 local-use NAT64 (`64:ff9b:1::/48`), Well-Known NAT64 (`64:ff9b::/96`) carrying embedded reserved IPv4 addresses, 6to4, Teredo, and IPv4-compatible embedded private addresses unless explicitly allow-listed by `(host, port)`.
  - Per-hop redirect validation (max 5 hops): no public redirect into allow-listed internal `(host, port)` services; default ban on `https` → `http` downgrade.
  - Streaming decompression caps & CPU isolation: Feed **8 MiB**, Readability **4 MiB**, whole-chain timeout **25s**; XML/HTML parsing and iterative depth-bounded Readability DOM cleaning (`MAX_DOM_RENDER_DEPTH = 128`) run on semaphore-bounded `spawn_blocking` workers.
  - `SyncHttpClient` (desktop sync) disables redirects to prevent Bearer token leakage on redirect chains.
- **HTML Sanitization**: `sanitizeArticleHtml` runs DOMPurify as the final boundary before React rendering, stripping scripts/iframes/handlers and enforcing `rel="noopener noreferrer"` on links.