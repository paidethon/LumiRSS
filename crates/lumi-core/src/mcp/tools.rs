//! The nine spoiler-fenced MCP tools.
//!
//! Every tool in this module takes exactly one privileged input: a
//! `&ScopedFencedView<'_>`. There is no storage handle, no provider handle and no
//! raw SQLite access anywhere in this file, so the static spoiler-fence lint
//! (`scripts/check_agent_fence.mjs`) can prove that no MCP tool can widen the fence.
//!
//! Results are the locked fenced DTOs, serialized verbatim; this module never
//! reshapes, enriches or re-derives fenced content.

use serde::Serialize;
use serde_json::{json, Map, Value};

use crate::agent::ScopedFencedView;
use crate::error::{ErrorCode, LumiError};
use crate::models::{
    AgentAskRequest, AgentCardsRequest, AgentSummaryRequest, McpAccessScope,
    McpSubmitProposalRequest, ReadingCursor,
};

pub const TOOL_QUERY_STREAM: &str = "lumi_query_stream";
pub const TOOL_FENCED_CONTEXT: &str = "lumi_get_fenced_context";
pub const TOOL_SUMMARIZE_FENCED: &str = "lumi_summarize_fenced";
pub const TOOL_BUILD_CARDS_FENCED: &str = "lumi_build_cards_fenced";
pub const TOOL_ASK_FENCED: &str = "lumi_ask_fenced";
pub const TOOL_KNOWLEDGE_GRAPH: &str = "lumi_get_knowledge_graph";
pub const TOOL_SUBMIT_PROPOSAL: &str = "lumi_submit_proposal";
pub const TOOL_DAILY_DIGEST: &str = "lumi_get_daily_digest";
pub const TOOL_DUE_VOCAB: &str = "lumi_list_due_vocab";

/// Every tool name this server exposes, in `tools/list` order.
pub const TOOL_NAMES: [&str; 9] = [
    TOOL_QUERY_STREAM,
    TOOL_FENCED_CONTEXT,
    TOOL_SUMMARIZE_FENCED,
    TOOL_BUILD_CARDS_FENCED,
    TOOL_ASK_FENCED,
    TOOL_KNOWLEDGE_GRAPH,
    TOOL_SUBMIT_PROPOSAL,
    TOOL_DAILY_DIGEST,
    TOOL_DUE_VOCAB,
];

const DEFAULT_STREAM_LIMIT: u64 = 20;
const MAX_STREAM_LIMIT: u64 = 100;
const DEFAULT_CONTEXT_SPANS: u64 = 120;
const MAX_CONTEXT_SPANS: u64 = 400;
const DEFAULT_CONTEXT_CHARS: u64 = 24_000;
const MAX_CONTEXT_CHARS: u64 = 80_000;
const DEFAULT_VOCAB_LIMIT: u64 = 20;
const MAX_VOCAB_LIMIT: u64 = 100;
const MAX_TARGET_SENTENCES: u64 = 64;
const MAX_CARDS: u64 = 50;

/// Result of one `tools/call` dispatch.
#[derive(Debug)]
pub enum ToolCallOutcome {
    /// The tool ran and produced an MCP `CallToolResult` payload (success or a
    /// structured domain denial carried as `isError: true`).
    Result(Value),
    /// The tool exists but its arguments were malformed (`-32602`).
    InvalidParams(String),
    /// No tool with this name is registered (`-32601`).
    Unknown,
}

enum ToolStep {
    Ok(Value),
    Domain(LumiError),
}

/// Dispatch `tools/call` for `name` with `arguments`.
pub async fn call_tool(
    scoped_view: &ScopedFencedView<'_>,
    name: &str,
    arguments: &Value,
) -> ToolCallOutcome {
    let empty = Map::new();
    let args = match arguments {
        Value::Object(map) => map,
        Value::Null => &empty,
        _ => {
            return ToolCallOutcome::InvalidParams(
                "tool arguments must be a JSON object".to_string(),
            )
        }
    };

    let step = match name {
        TOOL_QUERY_STREAM => query_stream_step(scoped_view, args),
        TOOL_FENCED_CONTEXT => fenced_context_step(scoped_view, args),
        TOOL_SUMMARIZE_FENCED => summarize_step(scoped_view, args).await,
        TOOL_BUILD_CARDS_FENCED => build_cards_step(scoped_view, args).await,
        TOOL_ASK_FENCED => ask_step(scoped_view, args).await,
        TOOL_KNOWLEDGE_GRAPH => knowledge_graph_step(scoped_view, args),
        TOOL_SUBMIT_PROPOSAL => submit_proposal_step(scoped_view, args),
        TOOL_DAILY_DIGEST => daily_digest_step(scoped_view, args).await,
        TOOL_DUE_VOCAB => due_vocab_step(scoped_view, args),
        _ => return ToolCallOutcome::Unknown,
    };

    match step {
        Ok(ToolStep::Ok(value)) => ToolCallOutcome::Result(success_content(&value)),
        Ok(ToolStep::Domain(err)) => ToolCallOutcome::Result(domain_error_content(&err)),
        Err(message) => ToolCallOutcome::InvalidParams(message),
    }
}

// ==================== Tool implementations ====================

fn query_stream_step(
    scoped_view: &ScopedFencedView<'_>,
    args: &Map<String, Value>,
) -> Result<ToolStep, String> {
    let query = opt_str(args, "query")?;
    let unread_only = opt_bool(args, "unread_only", true)?;
    let starred_only = opt_bool(args, "starred_only", false)?;
    let folder = opt_str(args, "folder")?;
    let limit = opt_int(args, "limit", DEFAULT_STREAM_LIMIT, 1, MAX_STREAM_LIMIT)? as usize;

    match scoped_view.query_stream(
        query.as_deref(),
        unread_only,
        starred_only,
        folder.as_deref(),
        limit,
    ) {
        Ok(items) => value_step(&items),
        Err(err) => Ok(ToolStep::Domain(err)),
    }
}

fn fenced_context_step(
    scoped_view: &ScopedFencedView<'_>,
    args: &Map<String, Value>,
) -> Result<ToolStep, String> {
    let document_id = req_str(args, "document_id")?;
    let max_cursor = opt_cursor(args, "max_cursor")?;
    let max_spans = opt_int(
        args,
        "max_spans",
        DEFAULT_CONTEXT_SPANS,
        1,
        MAX_CONTEXT_SPANS,
    )? as u32;
    let max_chars = opt_int(
        args,
        "max_chars",
        DEFAULT_CONTEXT_CHARS,
        500,
        MAX_CONTEXT_CHARS,
    )? as u32;
    let include_footnotes = opt_bool(args, "include_footnotes", false)?;

    match scoped_view.get_fenced_context(
        &document_id,
        max_cursor,
        max_spans,
        max_chars,
        include_footnotes,
    ) {
        Ok(context) => value_step(&context),
        Err(err) => Ok(ToolStep::Domain(err)),
    }
}

async fn summarize_step(
    scoped_view: &ScopedFencedView<'_>,
    args: &Map<String, Value>,
) -> Result<ToolStep, String> {
    let target_sentences = match opt_int(args, "target_sentences", 0, 1, MAX_TARGET_SENTENCES)? {
        0 => None,
        value => Some(value as u16),
    };
    let req = AgentSummaryRequest {
        document_id: req_str(args, "document_id")?,
        target_sentences,
        include_footnotes: opt_bool(args, "include_footnotes", false)?,
        provider_id: opt_str(args, "provider_id")?,
        max_cursor: opt_cursor(args, "max_cursor")?,
    };

    match scoped_view.summarize_fenced(&req).await {
        Ok(response) => value_step(&response),
        Err(err) => Ok(ToolStep::Domain(err)),
    }
}

async fn build_cards_step(
    scoped_view: &ScopedFencedView<'_>,
    args: &Map<String, Value>,
) -> Result<ToolStep, String> {
    // `provider_id` is accepted for client symmetry with the other agent tools, but
    // card extraction is provider-pinned by the scoped view (local deterministic
    // under ReadFencedOnly), so the value is validated and intentionally unused.
    let _provider_hint = opt_str(args, "provider_id")?;
    let max_cards = match opt_int(args, "max_cards", 0, 1, MAX_CARDS)? {
        0 => None,
        value => Some(value as u16),
    };
    let req = AgentCardsRequest {
        document_id: req_str(args, "document_id")?,
        max_cards,
        include_footnotes: opt_bool(args, "include_footnotes", false)?,
        max_cursor: opt_cursor(args, "max_cursor")?,
    };

    match scoped_view.build_cards_fenced(&req).await {
        Ok(response) => value_step(&response),
        Err(err) => Ok(ToolStep::Domain(err)),
    }
}

async fn ask_step(
    scoped_view: &ScopedFencedView<'_>,
    args: &Map<String, Value>,
) -> Result<ToolStep, String> {
    let req = AgentAskRequest {
        document_id: req_str(args, "document_id")?,
        thread_id: opt_str(args, "thread_id")?,
        question: req_str(args, "question")?,
        include_footnotes: opt_bool(args, "include_footnotes", false)?,
        provider_id: opt_str(args, "provider_id")?,
        max_cursor: opt_cursor(args, "max_cursor")?,
    };

    match scoped_view.ask_fenced(&req).await {
        Ok(response) => value_step(&response),
        Err(err) => Ok(ToolStep::Domain(err)),
    }
}

fn knowledge_graph_step(
    scoped_view: &ScopedFencedView<'_>,
    args: &Map<String, Value>,
) -> Result<ToolStep, String> {
    let filter_document_id = opt_str(args, "filter_document_id")?;
    match scoped_view.get_knowledge_graph(filter_document_id.as_deref()) {
        Ok(graph) => value_step(&graph),
        Err(err) => Ok(ToolStep::Domain(err)),
    }
}

fn submit_proposal_step(
    scoped_view: &ScopedFencedView<'_>,
    args: &Map<String, Value>,
) -> Result<ToolStep, String> {
    let payload = Value::Object(args.clone());
    let req: McpSubmitProposalRequest = serde_json::from_value(payload)
        .map_err(|err| format!("invalid proposal payload: {}", one_line(&err.to_string())))?;

    match scoped_view.submit_proposal(&req) {
        Ok(proposal) => value_step(&proposal),
        Err(err) => Ok(ToolStep::Domain(err)),
    }
}

async fn daily_digest_step(
    scoped_view: &ScopedFencedView<'_>,
    args: &Map<String, Value>,
) -> Result<ToolStep, String> {
    let generate_if_missing = opt_bool(args, "generate_if_missing", false)?;
    if generate_if_missing && scoped_view.scope() == McpAccessScope::ReadFencedOnly {
        return Ok(ToolStep::Domain(LumiError::new(
            crate::error::ErrorCode::Forbidden,
            "ReadFencedOnly MCP scope cannot generate daily digests",
        )));
    }
    let provider_id = opt_str(args, "provider_id")?;

    match scoped_view
        .get_daily_digest(generate_if_missing, provider_id)
        .await
    {
        Ok(digest) => value_step(&digest),
        Err(err) => Ok(ToolStep::Domain(err)),
    }
}

fn due_vocab_step(
    scoped_view: &ScopedFencedView<'_>,
    args: &Map<String, Value>,
) -> Result<ToolStep, String> {
    let limit = opt_int(args, "limit", DEFAULT_VOCAB_LIMIT, 1, MAX_VOCAB_LIMIT)? as usize;
    let filter_document_id = opt_str(args, "filter_document_id")?;

    match scoped_view.list_due_vocab(limit, filter_document_id.as_deref()) {
        Ok(items) => value_step(&items),
        Err(err) => Ok(ToolStep::Domain(err)),
    }
}

// ==================== MCP result envelopes ====================

fn success_content(value: &Value) -> Value {
    let text = serde_json::to_string(value).unwrap_or_else(|_| "{}".to_string());
    json!({
        "content": [{ "type": "text", "text": text }],
        "isError": false
    })
}

fn domain_error_content(err: &LumiError) -> Value {
    let payload = json!({
        "code": domain_error_code(err),
        "message": safe_domain_message(err),
    });
    let text = serde_json::to_string(&payload)
        .unwrap_or_else(|_| "{\"code\":\"internal\",\"message\":\"request failed\"}".to_string());
    json!({
        "content": [{ "type": "text", "text": text }],
        "isError": true
    })
}

/// Stable, machine-readable snake_case error code for MCP clients.
pub fn domain_error_code(err: &LumiError) -> String {
    match serde_json::to_value(err.code()) {
        Ok(Value::String(code)) => code,
        _ => "internal".to_string(),
    }
}

/// Sanitized error message. Internal/storage failures never leak SQL, paths or
/// stack frames to the remote agent.
pub fn safe_domain_message(err: &LumiError) -> String {
    match err {
        LumiError::Domain {
            code: ErrorCode::Internal,
            ..
        }
        | LumiError::Domain {
            code: ErrorCode::StorageError,
            ..
        }
        | LumiError::Domain {
            code: ErrorCode::SchemaMismatch,
            ..
        } => "the fenced store could not complete this request".to_string(),
        LumiError::Domain { message, .. } => one_line(message),
        _ => "the fenced store could not complete this request".to_string(),
    }
}

fn one_line(message: &str) -> String {
    let flattened: String = message
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    let trimmed = flattened.trim();
    if trimmed.chars().count() <= 300 {
        return trimmed.to_string();
    }
    let clipped: String = trimmed.chars().take(300).collect();
    format!("{clipped}...")
}

// ==================== Argument parsing ====================

fn value_step<T: Serialize>(value: &T) -> Result<ToolStep, String> {
    match serde_json::to_value(value) {
        Ok(value) => Ok(ToolStep::Ok(value)),
        Err(_) => Err("failed to serialize the fenced response".to_string()),
    }
}

fn opt_str(args: &Map<String, Value>, key: &str) -> Result<Option<String>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(format!("parameter '{key}' must be a string")),
    }
}

fn req_str(args: &Map<String, Value>, key: &str) -> Result<String, String> {
    match opt_str(args, key)? {
        Some(text) if !text.trim().is_empty() => Ok(text),
        _ => Err(format!("missing required string parameter '{key}'")),
    }
}

fn opt_bool(args: &Map<String, Value>, key: &str, default: bool) -> Result<bool, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Bool(flag)) => Ok(*flag),
        Some(_) => Err(format!("parameter '{key}' must be a boolean")),
    }
}

fn opt_int(
    args: &Map<String, Value>,
    key: &str,
    default: u64,
    min: u64,
    max: u64,
) -> Result<u64, String> {
    let raw = match args.get(key) {
        None | Some(Value::Null) => return Ok(default),
        Some(Value::Number(number)) => number
            .as_u64()
            .or_else(|| {
                number
                    .as_i64()
                    .filter(|value| *value >= 0)
                    .map(|value| value as u64)
            })
            .ok_or_else(|| format!("parameter '{key}' must be a non-negative integer"))?,
        Some(_) => return Err(format!("parameter '{key}' must be a non-negative integer")),
    };
    if raw < min || raw > max {
        return Err(format!("parameter '{key}' must be between {min} and {max}"));
    }
    Ok(raw)
}

fn opt_cursor(args: &Map<String, Value>, key: &str) -> Result<Option<ReadingCursor>, String> {
    let raw = match args.get(key) {
        None | Some(Value::Null) => return Ok(None),
        Some(value) => value,
    };
    let map = raw
        .as_object()
        .ok_or_else(|| format!("parameter '{key}' must be an object"))?;

    let chapter_index = cursor_index(map, &["chapter_index", "chapter"])
        .ok_or_else(|| format!("parameter '{key}.chapter_index' must be a non-negative integer"))?;
    let block_index = cursor_index(map, &["block_index", "block"])
        .ok_or_else(|| format!("parameter '{key}.block_index' must be a non-negative integer"))?;
    let sentence_index = cursor_index(map, &["sentence_index", "sentence"]).ok_or_else(|| {
        format!("parameter '{key}.sentence_index' must be a non-negative integer")
    })?;

    let scroll_ratio = match map.get("scroll_ratio") {
        None | Some(Value::Null) => 0.0,
        Some(Value::Number(number)) => number.as_f64().unwrap_or(0.0),
        Some(_) => return Err(format!("parameter '{key}.scroll_ratio' must be a number")),
    };
    let media_position_ms = match map.get("media_position_ms") {
        None | Some(Value::Null) => None,
        Some(Value::Number(number)) => number.as_u64(),
        Some(_) => {
            return Err(format!(
                "parameter '{key}.media_position_ms' must be a non-negative integer"
            ))
        }
    };

    Ok(Some(ReadingCursor {
        chapter_index,
        block_index,
        sentence_index,
        scroll_ratio,
        media_position_ms,
        revision_id: opt_str(map, "revision_id")?,
    }))
}

fn cursor_index(map: &Map<String, Value>, keys: &[&str]) -> Option<u32> {
    keys.iter().find_map(|key| match map.get(*key) {
        Some(Value::Number(number)) => number.as_u64().and_then(|value| u32::try_from(value).ok()),
        _ => None,
    })
}

// ==================== JSON Schema (`tools/list`) ====================

/// JSON Schema for all nine tools, in `TOOL_NAMES` order.
pub fn tool_definitions() -> Vec<Value> {
    vec![
        query_stream_tool(),
        fenced_context_tool(),
        summarize_tool(),
        build_cards_tool(),
        ask_tool(),
        knowledge_graph_tool(),
        submit_proposal_tool(),
        daily_digest_tool(),
        due_vocab_tool(),
    ]
}

fn cursor_schema() -> Value {
    json!({
        "type": "object",
        "description": "Exclusive spoiler fence upper bound (the reader's last observed position). Omit to use the stored reading progress.",
        "properties": {
            "chapter_index": { "type": "integer", "minimum": 0 },
            "block_index": { "type": "integer", "minimum": 0 },
            "sentence_index": { "type": "integer", "minimum": 0 },
            "scroll_ratio": { "type": "number", "minimum": 0.0, "maximum": 1.0, "default": 0.0 },
            "revision_id": { "type": "string" },
            "media_position_ms": { "type": "integer", "minimum": 0 }
        },
        "required": ["chapter_index", "block_index", "sentence_index"],
        "additionalProperties": false
    })
}

fn citation_schema() -> Value {
    json!({
        "type": "object",
        "description": "Coordinate citation produced by a fenced tool. Never fabricate these values.",
        "properties": {
            "document_id": { "type": "string" },
            "revision_id": { "type": "string" },
            "chapter_index": { "type": "integer", "minimum": 0 },
            "block_index": { "type": "integer", "minimum": 0 },
            "sentence_index": { "type": "integer", "minimum": 0 },
            "char_start": { "type": "integer", "minimum": 0 },
            "char_end": { "type": "integer", "minimum": 0 },
            "quote_sha256": { "type": "string" },
            "quote_prefix": { "type": "string" }
        },
        "required": [
            "document_id",
            "revision_id",
            "chapter_index",
            "block_index",
            "sentence_index",
            "char_start",
            "char_end",
            "quote_sha256",
            "quote_prefix"
        ],
        "additionalProperties": false
    })
}

fn query_stream_tool() -> Value {
    json!({
        "name": TOOL_QUERY_STREAM,
        "title": "Query the reading stream",
        "description": "List stream articles (metadata, summaries and honest reading state) filtered by keyword, unread/starred status and folder. Fenced book bodies are never returned by this tool.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "query": { "type": "string", "description": "Optional keyword query over stream metadata." },
                "unread_only": { "type": "boolean", "default": true, "description": "Only return items that are not marked read." },
                "starred_only": { "type": "boolean", "default": false, "description": "Only return starred items." },
                "folder": { "type": "string", "description": "Optional folder name filter." },
                "limit": { "type": "integer", "minimum": 1, "maximum": 100, "default": 20, "description": "Maximum number of items to return." }
            },
            "additionalProperties": false
        }
    })
}

fn fenced_context_tool() -> Value {
    json!({
        "name": TOOL_FENCED_CONTEXT,
        "title": "Read fenced document context",
        "description": "Return ranked visible spans of one document, strictly bounded by the exclusive spoiler fence derived from the reader's last observed position. Content past the fence is never returned.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "document_id": { "type": "string", "description": "Document identifier." },
                "max_cursor": cursor_schema(),
                "max_spans": { "type": "integer", "minimum": 1, "maximum": 400, "default": 120 },
                "max_chars": { "type": "integer", "minimum": 500, "maximum": 80000, "default": 24000 },
                "include_footnotes": { "type": "boolean", "default": false, "description": "Include footnote chapters that are already inside the fence." }
            },
            "required": ["document_id"],
            "additionalProperties": false
        }
    })
}

fn summarize_tool() -> Value {
    json!({
        "name": TOOL_SUMMARIZE_FENCED,
        "title": "Summarize inside the fence",
        "description": "Summarize only the content at or before the spoiler fence. Every returned statement carries coordinate citations; content past the fence is neither read nor inferred.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "document_id": { "type": "string", "description": "Document identifier." },
                "provider_id": { "type": "string", "description": "Optional AI provider identifier. ReadFencedOnly tokens are pinned to the local deterministic provider." },
                "target_sentences": { "type": "integer", "minimum": 1, "maximum": 64, "description": "Desired number of summary sentences." },
                "include_footnotes": { "type": "boolean", "default": false },
                "max_cursor": cursor_schema()
            },
            "required": ["document_id"],
            "additionalProperties": false
        }
    })
}

fn build_cards_tool() -> Value {
    json!({
        "name": TOOL_BUILD_CARDS_FENCED,
        "title": "Build fenced character and concept cards",
        "description": "Extract character/concept cards from the fenced part of one document. Cards are anchored to visible spans only and never describe unread plot.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "document_id": { "type": "string", "description": "Document identifier." },
                "provider_id": { "type": "string", "description": "Accepted for symmetry with the other agent tools; card extraction is provider-pinned by the scoped view." },
                "max_cards": { "type": "integer", "minimum": 1, "maximum": 50 },
                "include_footnotes": { "type": "boolean", "default": false },
                "max_cursor": cursor_schema()
            },
            "required": ["document_id"],
            "additionalProperties": false
        }
    })
}

fn ask_tool() -> Value {
    json!({
        "name": TOOL_ASK_FENCED,
        "title": "Ask inside the fence",
        "description": "Ask one question about a document. The answer is grounded exclusively in visible spans with coordinate citations, and refuses to answer when the answer lies past the fence.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "document_id": { "type": "string", "description": "Document identifier." },
                "question": { "type": "string", "description": "Question about the visible part of the document." },
                "thread_id": { "type": "string", "description": "Optional follow-up thread identifier." },
                "provider_id": { "type": "string", "description": "Optional AI provider identifier. ReadFencedOnly tokens are pinned to the local deterministic provider." },
                "include_footnotes": { "type": "boolean", "default": false },
                "max_cursor": cursor_schema()
            },
            "required": ["document_id", "question"],
            "additionalProperties": false
        }
    })
}

fn knowledge_graph_tool() -> Value {
    json!({
        "name": TOOL_KNOWLEDGE_GRAPH,
        "title": "Read the fenced knowledge graph",
        "description": "Return knowledge entities and edges that are already fenced in. Unconfirmed proposals and out-of-fence material are excluded.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "filter_document_id": { "type": "string", "description": "Optional document identifier to restrict the snapshot." }
            },
            "additionalProperties": false
        }
    })
}

fn submit_proposal_tool() -> Value {
    json!({
        "name": TOOL_SUBMIT_PROPOSAL,
        "title": "Submit a proposal for human confirmation",
        "description": "Queue a fenced knowledge proposal. Proposals are never applied automatically: they stay in needs_confirmation until the human confirms them, the server mints all primary keys, and scheduling overrides or reading-state changes are unrepresentable.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "proposal_kind": {
                    "type": "string",
                    "enum": ["entity", "edge", "note", "annotation", "vocab_card"],
                    "description": "Proposal family."
                },
                "title": { "type": "string", "description": "Short human-readable title." },
                "summary_md": { "type": "string", "description": "Markdown summary shown to the human reviewer." },
                "document_id": { "type": "string", "description": "Optional document this proposal was derived from." },
                "max_cursor": cursor_schema(),
                "citations": {
                    "type": "array",
                    "description": "Coordinate citations backing this proposal.",
                    "items": citation_schema()
                },
                "command": {
                    "type": "object",
                    "description": "Closed proposal command: propose_knowledge_entity | propose_knowledge_edge | propose_synthesis_note | propose_annotation | propose_vocab_card, tagged by the 'op' field. Primary keys are minted by the server on confirmation.",
                    "additionalProperties": true
                }
            },
            "required": ["proposal_kind", "title", "summary_md", "command"],
            "additionalProperties": false
        }
    })
}

fn daily_digest_tool() -> Value {
    json!({
        "name": TOOL_DAILY_DIGEST,
        "title": "Read the daily digest",
        "description": "Return the most recent fenced daily digest. ReadFencedOnly tokens can only read an existing digest; generation requires the read_and_propose scope.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "generate_if_missing": { "type": "boolean", "default": false, "description": "Generate today's digest when none exists. Requires read_and_propose scope (forbidden for read_fenced_only)." },
                "provider_id": { "type": "string", "description": "Optional AI provider identifier for generation." }
            },
            "additionalProperties": false
        }
    })
}

fn due_vocab_tool() -> Value {
    json!({
        "name": TOOL_DUE_VOCAB,
        "title": "List due vocabulary",
        "description": "List due vocabulary cards whose source position is already inside the fence. Cards beyond the fence are omitted.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "limit": { "type": "integer", "minimum": 1, "maximum": 100, "default": 20 },
                "filter_document_id": { "type": "string", "description": "Optional document identifier to restrict the list." }
            },
            "additionalProperties": false
        }
    })
}
