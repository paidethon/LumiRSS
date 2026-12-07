# Roadmap (LumiRSS v3)

## M0 — Dual-Habitat Core & Foundation (Completed)

- [x] Archive legacy v2 branches to `archive/*` Git tags & clean repository tree
- [x] `crates/lumi-core`: SQLite WAL `ControlStore` & `UserStore`, `commit_events` + `rebuild_projections`, `chapter -> block -> sentence` coordinate indexer, FTS5 `trigram` search, `SsrfGuard`, `SecretVault`
- [x] `crates/lumid`: Single-binary Axum server with `rust-embed` Web assets, initial `/setup`, one-time expiring invites, isolated per-user SQLite stores, `/api/v1/*` & delta event sync endpoints
- [x] `crates/lumi-typegen` & `crates/lumi-cli`: Zero-drift TypeScript contract codegen and headless CLI
- [x] `packages/ui`, `apps/web`, `apps/desktop`: `@base-ui/react` primitives, `--lumi-*` themes (`stone-light`, `paper-ink`, `stone-dark`, `eink`), `HttpTransport` + `TauriIpcTransport`, 3-pane responsive shell, sentence focus mode, coordinate annotations

## M1 — Live Feed Ingestion & 24/7 Scheduler (Next)

- [ ] Conditional-GET (`ETag` / `Last-Modified`), exponential backoff, bounded worker pool in `lumi-core` & `lumid` scheduler
- [ ] RSS 2.0 / Atom / JSON Feed parser + Readability full-text extraction + OPML import/export
- [ ] Desktop <-> `lumid` background delta sync client loop

## M2 — Universal Site Capture & Multi-Modal Views

- [ ] Zero-RSSHub CMS & Site Catalog auto-discovery engine + declarative CSS/XPath rules + RSSHub bridge
- [ ] Gallery masonry view, threaded forum view, HLS/DASH clean media & podcast player
- [ ] On-device TF-IDF / Bigram anti-bubble rerank, cross-source story deduplication, `IF-THEN` filter rules

## M3 — Bookshelf Unification, Offline Translation & E2EE Sync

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
