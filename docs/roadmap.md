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

## M3 — Bookshelf Unification, Offline Translation & E2EE Sync (Next)

- [ ] `foliate-js` integration for EPUB / PDF / Markdown / IMAP Newsletters sharing the unified coordinate model
- [ ] Paragraph-level bilingual translation (offline neural + BYOK DeepL/LLM) & inline dictionary/vocabulary deck
- [ ] WebDAV / S3 end-to-end encrypted (E2EE) event & blob sync

## M4 — Coordinate-Aware Reading Agent & Living Memory

- [ ] `<reading_cursor>` context assembly, Spoiler Fence, `<source trusted="false">` prompt-injection defense
- [ ] Cross-stream & cross-book entity/highlight memory consolidation over SQLite FTS5 + offline `TF-IDF + TextRank` instant summaries
- [ ] Scheduled citation-linked daily digests

## M5 — Sandboxed WASM Plugins, MCP Server & Mobile Builds

- [ ] QuickJS / WASM unified `Domains / Contributions / Services` plugin runtime (UI + Agent shared contract)
- [ ] Built-in MCP Server & Agent `SKILL.md`
- [ ] Signed desktop bundles + Tauri Mobile (Android / iOS) release pipelines