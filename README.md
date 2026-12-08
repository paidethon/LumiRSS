# LumiRSS v3.0.0 (GA)

**Stream-to-Knowledge, Local-First & Single-Binary Self-Hosted Reading Engine.**

LumiRSS `v3.0.0` (GA) unifies high-throughput feed triage (**Fast Stream**) and coordinate-addressed long-form reading (**Calm Reader**) on a single Rust + SQLite WAL event-sourced core (`lumi-core`).

## Highlights (M0–M5 · v3.0.0 GA)

- **Dual-Habitat, Single Binary + Offline Desktop**:
  - **`lumid`**: Self-contained Axum server + embedded React 19 Web/PWA + invite-based physically isolated multi-account SQLite stores (`control.sqlite` + `users/<uid>/lumi.sqlite`) — zero FreshRSS, zero PHP, zero PostgreSQL, zero Redis.
  - **Tauri 2 Desktop** (`apps/desktop`): Pure offline local-first shell over `lumi-core` (with mobile entry-point alignment `#[cfg_attr(mobile, tauri::mobile_entry_point)]`), optional delta sync to remote `lumid`.
  - **`lumi` CLI**: Headless discover, capture preview, rules, search, bookshelf, dictionary, vocabulary, translation, E2EE sync, reading agent, synthesis export, Ed25519 plugin signing/trust/registry, `mcp serve` (`stdio`) + `mcp skill`, online hot `backup create`/`verify`, projection rebuild, and invite management.
- **Zero-RSSHub Site Discovery & Declarative Web Capture**: Four-stage `SiteDiscoveryEngine`, embedded `SiteCatalog`, declarative CSS `SiteCaptureRule`, `SourceKind::WebCapture` polling, and operator-configured RSSHub bridge — all SSRF-guarded in `lumi-core`.
- **Native Multi-Modal Views & Mobile/Touch UX**: Gallery masonry, threaded forum layout, ad-free podcast / video / HLS player with `ReadingCursor.media_position_ms` LWW resume (never auto-marks read), `<= 900px` mobile bottom-nav 3-pane switcher, safe-area insets, `>= 44px` touch targets, and `React.lazy` / `manualChunks` dynamic code splitting (`< 500 kB` chunks).
- **On-Device Intelligence & Rules**: CJK Bigram / Latin stemmer TF-IDF anti-bubble rerank, 64-bit SimHash cross-source story deduplication, ReDoS-safe `IF-THEN` filter rules, and `(published_at, id)` keyset stream pagination.
- **Coordinate-Addressed Calm Reader + FTS5 `trigram` Search**: `chapter → block → sentence` focus mode, persistent highlights with purely functional commutative `Annotation.revision_id` re-anchoring across out-of-order sync and revision shrinks, and millisecond CJK & English substring search.
- **Multi-Chapter Bookshelf (M3)**: EPUB 2/3, PDF, Markdown and RFC 822 `.eml` / IMAP newsletters import into one coordinate model, stored as per-tenant content-addressed blobs (`users/<uid>/blobs/<sha256[0..2]>/<sha256>`, `0600`) with resumable chunked upload and reference-gated blob reads. Parsers are pure Rust and hostile-input hardened (ZIP bomb / traversal / duplicate entry, XXE `<!ENTITY` / internal DTD, PDF `/JS` & `/OpenAction` stripping, code-fence-aware Markdown chapter splitting). Chapters travel as ≤192 KiB `AttachLibraryChapter` event parts that reassemble order-independently, and `foliate-js` EPUB CFI ↔ Lumi coordinates stay in sync.
- **Bilingual Translation, Offline Dictionary & FSRS-5 Vocabulary (M3)**: `local_neural` offline translation plus BYOK OpenAI-compatible / DeepL / Anthropic / Ollama behind a zero-redirect `SsrfGuard`, cached in an operational overlay that never mutates `plain_text` or `is_read`. A compiled-in core dictionary with morphological lemma fallback answers lookups offline, and vocabulary cards use deterministic `vc_<uuidv8>` identities with pure FSRS-5 scheduling and independent metadata/scheduling LWW convergence.
- **Lumi E2EE v3 Zero-Knowledge Sync (M3)**: `VaultManifestV3` with `argon2id` (`m=65536 KiB, t=3, p=4`) and a strict pre-KDF parameter whitelist, four domain-separated `HKDF-SHA256` subkeys, a write-ahead immutable `e2ee_outbox`, `LPK1` chunked event packs (preserving unknown future `EventActor` identifiers verbatim), `LBLOB1` 256 KiB framed blobs under opaque HMAC object paths, MAC-signed `PeerHeadManifest`, `store_epoch` fork detection, and passphrase rotation that never re-encrypts historical packs or blobs.
- **Hard Spoiler-Fence Reading Agent & Knowledge Synthesis (M4)**: Revision-bound `ReadingCursor`, whole-document fail-closed `FencedStoreView` (`Φ(C)` block-clamped sentence slicing + 1-hop nonlinear `Ref(C)` footnotes + intra-chapter TOC gating), `<source trusted="false">` prompt-injection escaping, two-tier buffered `OutputFenceGuard` (including cross-statement 8-char CJK split-reassembly defense), offline `TF-IDF + TextRank` (`local_deterministic`), connect-time `SsrfSafeDnsResolver` (`NonPublicOnly` for ungranted Ollama), event-sourced `ke_<uuidv8>`/`kd_<uuidv8>` knowledge graph, scheduled citation-linked daily digests, and idempotent managed-block Obsidian/Markdown export.
- **Ed25519 Signed Plugin Packages, Tombstone Trust Roots & Freshness-Bound Registry (M5 Pillar 1)**: Raw-byte `PluginPackageV1` signing (`ed25519-dalek` strict verification over `manifest_raw_json` + `entry_sha256`), fingerprint-pinned trust roots with permanent non-deletable revocation tombstones (`server_plugin_trust_roots` on `lumid` and `local_plugin_trust_roots` on Desktop), SemVer anti-downgrade, cross-publisher change secret erasure, reserved route ID rejection (`trust-roots`, `audit`, `registry`, `packages`), and public-HTTPS-only freshness-bound `PluginRegistryIndexV1` (`sequence`, `issued_at`, `expires_at`, monotonic `plugin_registry_watermarks`).
- **`wasmi` Zero-JIT `wasm32` Bytecode Sandbox (M5 Pillar 2)**: Off-worker `spawn_blocking` interpreted execution (`consume_fuel`, `5M` default fuel clamped `10k..=25M`, `16 MiB` linear memory cap, `5s` wall-clock deadline, bounded recursion stack, `32` host calls max, zero WASI / non-`lumi_host` imports), checked pointer slicing across all 4 ABI boundaries, taint-tracked network egress isolation (`tainted_egress_blocked`), per-plugin spoiler circuit breaker (`>= 3` violations in 10 minutes auto-disables plugin and clears grants), and synchronous `plugin/<id>/secret/` erasure on uninstall.
- **Built-in Dual-Transport Spoiler-Fenced MCP Server & `SKILL.md` (M5 Pillar 3)**: Shared JSON-RPC 2.0 engine (`lumi mcp serve` bounded 1 MiB `stdio` + `POST /api/v1/mcp` authenticated exclusively by scoped `lumi_mcp_<48hex>` SHA-256 PATs with `read_fenced_only` / `read_and_propose` scopes and `1..=365` day TTL), 9 fenced tools behind self-contained `ScopedFencedView` (zero query exemption, overwrite-safe server-minted proposal UUIDs, single-transaction atomic CAS confirmation), per-document `"mcp_external"` `ai_egress_grants` + audit logging, and embedded `LUMI_MCP_SKILL_MD` (`lumi://skill` / `GET /api/v1/mcp/skill` / `lumi mcp skill`).
- **Online Hot Backup & Least-Privilege Multi-Platform Releases (M5 Pillar 4)**: Non-blocking read-only `VACUUM INTO` snapshot + shared CAS blob-GC guard (`backup-manifest.json` + SHA-256 stream verification), defensive `verify_backup` (`SQLITE_OPEN_READ_ONLY`, `SQLITE_DBCONFIG_DEFENSIVE`, `trusted_schema=OFF`, `query_only=ON`, zero triggers/views, canonical 64-hex blob digest checks), and least-privilege CI/release pipelines isolating read-only build jobs from `sign-and-publish`.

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

# Bookshelf: import a book/newsletter into the CAS + event-sourced shelf, then inspect chapters
lumi library import ./books/dune.epub --db ./data/users/<uid>/lumi.sqlite
lumi library chapters <document_id> --db ./data/users/<uid>/lumi.sqlite --chapter 0

# Offline dictionary + FSRS-5 vocabulary deck
lumi dictionary lookup "running" --db ./data/users/<uid>/lumi.sqlite
lumi vocab stats --db ./data/users/<uid>/lumi.sqlite
lumi vocab add "serendipity" "fortunate discovery" --context "a serendipity of light"
lumi vocab review vc_<uuidv8> --rating good

# Non-destructive bilingual translation of one chapter's blocks
lumi translate <document_id> --chapter-index 0 --blocks 0,1,2 --target-lang zh-CN

# Zero-knowledge E2EE vault (WebDAV / S3) — setup, unlock, rotate, sync
lumi e2ee init --backend web_dav --endpoint-url https://dav.example.com \
  --bucket-or-root lumi --passphrase "correct horse battery staple"
lumi e2ee status
lumi e2ee rotate-passphrase --old-passphrase "…" --new-passphrase "…"
lumi e2ee sync

# Ed25519 plugin signing, trust-root governance & sandboxed WASM plugins
lumi plugin keygen --key-id my-pub --out-secret ./pub.key --out-public ./pub.pub
lumi plugin sign --manifest ./manifest.json --wasm ./plugin.wasm --key-id my-pub \
  --secret-key ./pub.key --out ./plugin.pkg.json
lumi plugin trust-add --db ./data/lumi.sqlite --key-id my-pub --label "My Publisher" --pubkey ./pub.pub
lumi plugin install-package --db ./data/lumi.sqlite --package ./plugin.pkg.json
lumi plugin eval my_plugin --db ./data/lumi.sqlite --document-id <document_id>

# Built-in spoiler-fenced MCP server (stdio) & embedded SKILL.md
lumi mcp skill
lumi mcp serve --db ./data/lumi.sqlite --read-only

# Non-blocking online hot backup (VACUUM INTO + CAS blobs) & defensive verification
lumi backup create --db ./data/lumi.sqlite --out ./backups/snap-001
lumi backup verify --dir ./backups/snap-001

# Run full workspace verification gate
pnpm check
```

## API Overview (`/api/v1/*`)

All routes are session-scoped: `user_id` comes exclusively from the server-verified Cookie/Bearer session, never from the request body.

| Area | Routes |
| :--- | :--- |
| Auth & admin | `POST /auth/setup`, `/auth/login`, `/auth/logout`, `/auth/activate`, `/auth/register`; `GET /auth/me`; `GET/POST /auth/mcp-tokens`, `DELETE /auth/mcp-tokens/{id}`, `POST /auth/mcp-tokens/revoke-all`; `GET/POST /admin/users`, `/admin/invites`; `PUT /admin/registration-policy` |
| Stream & search | `GET/POST /documents/stream`, `GET /documents/detail`, `POST /documents/extract`, `GET /search` |
| Feeds & OPML | `POST /sources/subscribe`, `/sources/refresh`, `/sources/discover`, `/sources/preview-capture`, `/sources/subscribe-capture`, `GET /sources/catalog`, `GET/POST /opml/*` |
| Rules | `GET /rules`, `POST /rules/apply` |
| Sync | `POST /events/commit`, `POST /sync/push`, `GET /sync/pull` |
| Blobs & bookshelf | `POST /blobs/uploads`, `PUT /blobs/uploads/{upload_id}`, `POST /blobs/uploads/{upload_id}/complete`, `GET /blobs/{sha256}` (`Range`, `403` unreferenced / `404 BlobMissing`), `POST /library/import`, `GET /documents/{id}/chapters/{chapter_index}`, `GET/PUT /mailbox/imap`, `POST /mailbox/imap/pull` |
| Translation | `GET/POST /translation/providers`, `DELETE /translation/providers/{id}`, `POST /translation/blocks` |
| Dictionary & vocabulary | `GET /dictionary/lookup`, `POST /dictionary/import`, `GET /vocab/cards`, `GET /vocab/stats`, `POST /vocab/review` |
| E2EE | `GET /e2ee/status`, `POST /e2ee/configure`, `/e2ee/unlock`, `/e2ee/rotate-passphrase`, `/e2ee/sync` |
| Reading Agent & AI | `GET/PUT /agent/fence-settings`, `POST /agent/context`, `/agent/summarize`, `/agent/cards`, `/agent/ask`, `GET /agent/threads`, `/agent/threads/{id}`, `GET/POST /ai/providers`, `DELETE /ai/providers/{id}`, `GET/POST /ai/egress-grants`, `DELETE /ai/egress-grants/{id}` |
| Synthesis & digests | `GET /synthesis/graph`, `POST /synthesis/extract`, `/synthesis/proposals/{id}/confirm`, `/synthesis/proposals/{id}/discard`, `/synthesis/entities/merge`, `GET /synthesis/digests`, `POST /synthesis/digests/generate`, `/synthesis/export`, `/synthesis/export-zip` |
| Plugins & registry | `GET/POST /plugins`, `POST /plugins/package`, `DELETE /plugins/{id}`, `POST /plugins/{id}/grants`, `POST /plugins/{id}/evaluate`, `POST /plugins/{id}/secrets`, `GET /plugins/audit`, `GET/POST /plugins/trust-roots`, `DELETE /plugins/trust-roots/{key_id}`, `POST /plugins/registry/fetch`, `POST /plugins/registry/install` |
| MCP server | `POST /mcp` (scoped `Authorization: Bearer lumi_mcp_...` PAT only; zero cookies), `GET /mcp/skill` (`text/markdown`) |
| Maintenance | `GET /health`, `GET /bootstrap`, `GET /workspace`, `POST /maintenance/rebuild-projections`, `POST /maintenance/backup-selfcheck` |

Blob downloads always answer `application/octet-stream` with `X-Content-Type-Options: nosniff`, `Content-Disposition: attachment`, and `Content-Security-Policy: sandbox; default-src 'none'`.

## Production Deployment (`lumid`)

`lumid` is a single static binary with the Web/PWA client embedded — no reverse-proxy rewrites, no PHP, no database server.

```bash
# Dedicated service account + persistent state root
sudo useradd --system --home /var/lib/lumid --shell /usr/sbin/nologin lumid
sudo install -d -o lumid -g lumid -m 0750 /var/lib/lumid

# Install the binary
sudo install -m 0755 target/release/lumid /usr/local/bin/lumid
```

`/etc/systemd/system/lumid.service`:

```ini
[Unit]
Description=LumiRSS v3 self-hosted reading engine
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=lumid
Group=lumid
# All state (control.sqlite, users/<uid>/lumi.sqlite, users/<uid>/blobs/) lives here.
Environment=LUMID_DATA_DIR=/var/lib/lumid
Environment=LUMID_BIND=127.0.0.1:8080
ExecStart=/usr/local/bin/lumid serve
Restart=on-failure
RestartSec=3
# Hardening: the data root is the only writable path.
NoNewPrivileges=true
PrivateTmp=true
ProtectSystem=strict
ProtectHome=true
ReadWritePaths=/var/lib/lumid

[Install]
WantedBy=multi-user.target
```

```bash
sudo systemctl daemon-reload
sudo systemctl enable --now lumid
```

Operational notes:

- **Online hot backups**: use `lumi backup create` / `lumi backup verify` (or `POST /api/v1/maintenance/backup-selfcheck` on `lumid`) for non-blocking `VACUUM INTO` + CAS blob snapshots verified with SHA-256 and defensive read-only checks. `SecretVault` files (`secrets.json` and `.secrets.json.master.key`) are intentionally excluded from portable backups; back up `/var/lib/lumid` together with `control.sqlite` when archiving a full server instance.
- `LUMID_DATA_DIR` / `LUMID_BIND` / `LUMID_POLL_INTERVAL_MS` / `LUMID_SSRF_ALLOW_HOSTS` / `LUMID_RSSHUB_BASE_URL` / `LUMID_TRUSTED_PROXIES` are the supported knobs; secrets stay in `secrets.json` (`0600`), never in SQLite or `domain_events`.
- Put TLS in front of `lumid` (reverse proxy or private network). Session cookies are `HttpOnly; SameSite=Lax`, and `verify_csrf_origin` enforces `Origin == Host` on mutating cookie requests (when `Origin` is absent, cross-site `Sec-Fetch-Site` is rejected, `Referer` host is verified if present, and a non-form `Content-Type` of `application/json` or `application/octet-stream` is required).
- **Legacy v2 `/sw.js` cache cleanup**: upgrading an instance that previously served the v2 PWA is safe — `lumid` answers `/sw.js` and `/service-worker.js` with a short self-unregistering service worker that deletes every `caches` entry and reloads open clients, so stale v2 offline shells cannot keep serving old assets. No manual cache purge is required.
- Restart after upgrades; migrations and `rebuild_projections()` are idempotent, and the operational tables (fetch validators, sync cursors, CAS metadata, translation cache, E2EE outbox) are preserved across rebuilds.

Architecture details live in [docs/architecture.md](docs/architecture.md); milestone scope lives in [docs/roadmap.md](docs/roadmap.md).

## License

GNU AGPL-3.0-or-later — see [LICENSE](LICENSE).
