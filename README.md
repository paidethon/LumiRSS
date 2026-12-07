# LumiRSS v3

**Stream-to-Knowledge, Local-First & Single-Binary Self-Hosted Reading Engine.**

LumiRSS v3 unifies high-throughput feed triage (**Fast Stream**) and coordinate-addressed long-form reading (**Calm Reader**) on a single Rust + SQLite WAL event-sourced core (`lumi-core`).

## Highlights (M0 Foundation)

- **Dual-Habitat Architecture**:
  - **`lumid` Single Binary**: Self-contained Axum server + embedded React 19 Web/PWA + invite-based physically isolated multi-account SQLite stores (`control.sqlite` + `users/<uid>/lumi.sqlite`) — zero FreshRSS, zero PHP, zero PostgreSQL, zero Redis.
  - **Tauri 2 Desktop**: Pure offline local-first desktop app (`apps/desktop`) backed directly by `lumi-core`.
  - **`lumi` CLI**: Headless inspection, search, projection rebuild, and invite management.
- **Coordinate-Addressed Reading (`chapter → block → sentence`)**: Sentence-by-sentence calm focus mode and persistent coordinate-anchored highlights & notes.
- **SQLite FTS5 `trigram` Search**: Millisecond CJK & English substring search with short-query fallback.

## Quick Start

```bash
# Regenerate/verify Rust -> TypeScript contracts
pnpm typegen

# Build embedded Web UI + single-binary lumid release
pnpm build:lumid

# Start self-hosted lumid on :8080
./target/release/lumid serve --bind 0.0.0.0:8080 --data-dir ./data

# Run full workspace verification gate
pnpm check
```

Architecture details live in [docs/architecture.md](docs/architecture.md); milestone scope lives in [docs/roadmap.md](docs/roadmap.md).

## License

GNU AGPL-3.0-or-later — see [LICENSE](LICENSE).
