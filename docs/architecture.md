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
                │  control.sqlite + Auth   │  │   Offline Local Mode   │
                │  TenantStorePool (uid)   │  └───────────┬────────────┘
                └──────────────┬───────────┘              │
                               └────────────┬─────────────┘
                                            ▼
                         ┌─────────────────────────────────────┐
                         │      crates/lumi-core (Rust)        │
                         │  • SQLite WAL + Schema Guard        │
                         │  • commit_events + Projections      │
                         │  • Chapter/Block/Sentence Offsets   │
                         │  • FTS5 trigram + LIKE Fallback     │
                         │  • SsrfGuard + 0600 SecretVault     │
                         └─────────────────────────────────────┘
```

## 2. Data & Isolation Model

| Store | Schema Kind | Ownership |
| :--- | :--- | :--- |
| `<data_dir>/control.sqlite` (`lumid` only) | `"control"` | `users` (Argon2id), `sessions` (SHA-256), `invites` (one-time SHA-256), `instance_settings`, `audit_log` |
| `<data_dir>/users/<uid>/lumi.sqlite` (`lumid`) or `<app_data>/lumi.sqlite` (Desktop) | `"user"` | `domain_events` (source of truth) + deterministic projections (`sources`, `subscriptions`, `documents`, `document_states`, `document_coordinates`, `annotations`, `documents_fts`) |
| `secrets.json` (`0600`) | File vault | Upstream/AI/sync secrets excluded from SQLite & event logs |

## 3. Event-Sourced Projections & Reading Coordinates

- Every domain mutation enters `UserStore::commit_events(actor, commands)` inside a single `BEGIN IMMEDIATE` transaction, appending `DomainEvent` rows (`seq`, `event_id` UUIDv7, monotonic `hlc_ts`, `actor`, `command_json`) and immediately updating read projections.
- `sources` (feed/site metadata & HTTP watermarks) and `subscriptions` (folder, `view_mode`, mute/pause) are strictly decoupled.
- `coordinates::build_coordinates` computes `block_offsets` and `sentence_offsets` on plain text at ingestion time, powering both Sentence-by-Sentence Focus Mode and coordinate-anchored `annotations`.
- Reading cursor merges by `progress_observed_at` (last-observed clock wins, supporting both forward reading and intentional backward page turns).

## 4. Security Boundaries

- **CSRF & Session Security**: `lumid` accepts `Authorization: Bearer` or `HttpOnly; SameSite=Lax` session cookies, verifying `Origin == Host` on mutating cookie requests. First-run `/api/v1/auth/setup` atomically locks once the first admin exists.
- **SSRF Defense**: `SsrfGuard` rejects non-`http(s)` schemes, URL credentials, `localhost`/`.local`/`.internal`, and private/loopback/link-local/CGNAT/metadata IPv4 & IPv6 ranges unless explicitly allow-listed.
- **HTML Sanitization**: `sanitizeArticleHtml` runs DOMPurify as the final boundary before React rendering, stripping scripts/iframes/handlers and enforcing `rel="noopener noreferrer"` on links.
