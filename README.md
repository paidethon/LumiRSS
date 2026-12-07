# LumiRSS v3

**Stream-to-Knowledge, Local-First & Single-Binary Self-Hosted Reading Engine.**

LumiRSS v3 unifies high-throughput feed triage (**Fast Stream**) and coordinate-addressed long-form reading (**Calm Reader**) on a single Rust + SQLite WAL event-sourced core (`lumi-core`).

## Highlights (M0–M2)

- **Dual-Habitat, Single Binary + Offline Desktop**:
  - **`lumid`**: Self-contained Axum server + embedded React 19 Web/PWA + invite-based physically isolated multi-account SQLite stores (`control.sqlite` + `users/<uid>/lumi.sqlite`) — zero FreshRSS, zero PHP, zero PostgreSQL, zero Redis.
  - **Tauri 2 Desktop** (`apps/desktop`): Pure offline local-first shell over `lumi-core`, optional delta sync to remote `lumid`.
  - **`lumi` CLI**: Headless discover, capture preview, rules, search, projection rebuild, and invite management.
- **Zero-RSSHub Site Discovery & Declarative Web Capture**: Four-stage `SiteDiscoveryEngine`, embedded `SiteCatalog`, declarative CSS `SiteCaptureRule`, `SourceKind::WebCapture` polling, and operator-configured RSSHub bridge — all SSRF-guarded in `lumi-core`.
- **Native Multi-Modal Views**: Gallery masonry, threaded forum layout, and ad-free podcast / video / HLS player with `ReadingCursor.media_position_ms` last-writer-wins resume across desktop and server (playback does not auto-mark read).
- **On-Device Intelligence & Rules**: CJK Bigram / Latin stemmer TF-IDF anti-bubble rerank, 64-bit SimHash cross-source story deduplication, ReDoS-safe `IF-THEN` filter rules, and `(published_at, id)` keyset stream pagination.
- **Coordinate-Addressed Calm Reader + FTS5 `trigram` Search**: `chapter → block → sentence` focus mode, persistent highlights, and millisecond CJK & English substring search.

## Quick Start

```bash
# Regenerate/verify Rust -> TypeScript contracts
pnpm typegen

# Build embedded Web UI + single-binary lumid release
pnpm build:lumid

# Start self-hosted lumid on :8080
./target/release/lumid serve --bind 0.0.0.0:8080 --data-dir ./data

# Site discovery & declarative capture (offline CLI against local lumi.sqlite)
lumi discover https://example.com
lumi preview-capture --url https://example.com --item-selector "article.post"

# Filter rules (command-expanded into domain events; safe for sync/rebuild)
lumi rules list --db ./data/users/<uid>/lumi.sqlite
lumi rules apply --db ./data/users/<uid>/lumi.sqlite

# Run full workspace verification gate
pnpm check
```

Architecture details live in [docs/architecture.md](docs/architecture.md); milestone scope lives in [docs/roadmap.md](docs/roadmap.md).

## License

GNU AGPL-3.0-or-later — see [LICENSE](LICENSE).