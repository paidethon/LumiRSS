//! Newline-delimited JSON-RPC 2.0 transport for `lumi mcp serve` (stdio).
//!
//! The reader is bounded: a peer that streams gigabytes without a newline cannot make
//! the process allocate more than [`MAX_STDIO_LINE_BYTES`]. Oversized frames are
//! drained to the next newline (or EOF) and answered with a single `-32600` frame.
//!
//! stdout carries protocol frames only — diagnostics must go to stderr, so this module
//! never prints or logs to the writer.

use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};

use crate::agent::ScopedFencedView;
use crate::error::LumiResult;

use super::protocol::{handle_mcp_jsonrpc_bounded, invalid_request_frame};

/// Maximum bytes of one stdio frame (excluding the terminating newline).
pub const MAX_STDIO_LINE_BYTES: usize = 1024 * 1024;

enum LineOutcome {
    Line(Vec<u8>),
    Oversized,
}

/// Serve MCP over newline-delimited JSON-RPC until the reader reaches EOF.
pub async fn serve_mcp_stdio<R, W>(
    scoped_view: &ScopedFencedView<'_>,
    mut reader: R,
    mut writer: W,
) -> LumiResult<()>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    loop {
        let outcome = match read_bounded_line(&mut reader).await? {
            None => break,
            Some(outcome) => outcome,
        };

        let frame = match outcome {
            LineOutcome::Line(line) => {
                if line.iter().all(|byte| byte.is_ascii_whitespace()) {
                    continue;
                }
                handle_mcp_jsonrpc_bounded(scoped_view, &line, MAX_STDIO_LINE_BYTES).await
            }
            LineOutcome::Oversized => Some(invalid_request_frame(
                "Invalid Request: stdio frame exceeds the 1 MiB MCP line limit",
            )),
        };

        if let Some(frame) = frame {
            writer.write_all(frame.as_bytes()).await?;
            writer.write_all(b"\n").await?;
            writer.flush().await?;
        }
    }

    writer.flush().await?;
    Ok(())
}

/// Read one bounded line. Returns `Ok(None)` on EOF with no pending bytes.
///
/// Memory is capped at `MAX_STDIO_LINE_BYTES + 1` bytes regardless of input size: once
/// the cap is exceeded the accumulated buffer is dropped and the remainder of the line
/// is consumed without being stored.
async fn read_bounded_line<R>(reader: &mut R) -> std::io::Result<Option<LineOutcome>>
where
    R: AsyncBufRead + Unpin,
{
    let mut line: Vec<u8> = Vec::new();
    let mut oversized = false;
    let mut consumed_any = false;

    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            if !consumed_any {
                return Ok(None);
            }
            if oversized {
                return Ok(Some(LineOutcome::Oversized));
            }
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            return Ok(Some(LineOutcome::Line(line)));
        }

        let (chunk_len, found_newline) = match available.iter().position(|byte| *byte == b'\n') {
            Some(position) => (position + 1, true),
            None => (available.len(), false),
        };
        let content_len = if found_newline {
            chunk_len - 1
        } else {
            chunk_len
        };

        if !oversized {
            if line.len() + content_len > MAX_STDIO_LINE_BYTES {
                oversized = true;
                line = Vec::new();
            } else {
                line.extend_from_slice(&available[..content_len]);
            }
        }

        reader.consume(chunk_len);
        consumed_any = true;

        if found_newline {
            if oversized {
                return Ok(Some(LineOutcome::Oversized));
            }
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            return Ok(Some(LineOutcome::Line(line)));
        }
    }
}
