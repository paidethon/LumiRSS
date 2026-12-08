//! Milestone M5 Pillar 3 — built-in spoiler-fenced MCP server.
//!
//! LumiRSS ships one JSON-RPC 2.0 engine with two transports:
//!
//! * `POST /api/v1/mcp` on `lumid`, authenticated exclusively by a scoped
//!   `Authorization: Bearer lumi_mcp_<48 hex>` token.
//! * `lumi mcp serve --db <path> [--vault <path>] [--read-only]`, a newline-delimited
//!   stdio loop for local-first desktop use.
//!
//! Both transports share [`protocol::handle_mcp_jsonrpc_bytes`] and the nine fenced
//! tools in [`tools`], and both accept exactly one privileged input: a
//! `&crate::agent::ScopedFencedView<'_>` whose fields are private and which exposes no
//! `Deref`, no `inner()` and no storage handle.
//!
//! Statically enforced invariants (`scripts/check_agent_fence.mjs`, `pnpm lint:agent-fence`):
//!
//! * no raw SQLite access, no `crate::db`, no `rusqlite`, no unfenced `*_store` types;
//! * no direct provider access — completions route through the scoped view only;
//! * no write mutators — `SetDocumentState`, `is_read`, `read_later` and the reading
//!   cursor are unreachable from MCP, so honest reading state (`F5`) is preserved;
//! * the embedded [`LUMI_MCP_SKILL_MD`] is a plain `&str` constant, never a file read,
//!   so no unapproved Markdown file ever lands on disk.
//!
//! Scope matrix (enforced by the scoped view, not by this module):
//!
//! | capability | `ReadFencedOnly` | `ReadAndPropose` |
//! | --- | --- | --- |
//! | fenced reads, resources, prompts | yes | yes |
//! | provider selection | local deterministic only | per fenced policy |
//! | `lumi_submit_proposal` | denied (`Forbidden`) | accepted as `needs_confirmation` |
//! | digest generation | downgraded to a read | allowed when asked |

pub mod protocol;
pub mod skill_template;
pub mod stdio;
pub mod tools;

pub use protocol::{
    handle_mcp_jsonrpc_bytes, invalid_request_frame, MAX_MCP_BODY_BYTES,
    PROTOCOL_VERSION_2024_11_05, PROTOCOL_VERSION_2025_03_26,
};
pub use skill_template::LUMI_MCP_SKILL_MD;
pub use stdio::{serve_mcp_stdio, MAX_STDIO_LINE_BYTES};
pub use tools::{tool_definitions, TOOL_NAMES};
