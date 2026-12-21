//! Server-sent events, as OpenAI-style chat streams send them.
//!
//! The byte stream is split into events at blank lines; each event's
//! `data:` lines are joined with `\n`. Chunk boundaries from the network
//! fall anywhere, including inside a UTF-8 character, so bytes are buffered
//! until a whole line is in.

use anyhow::{anyhow, bail, Result};
use serde_json::Value;

/// Maximum number of concurrent streamed tool calls accepted in one turn.
/// Bounds vector growth against untrusted or malformed SSE `index` values.
pub const MAX_TOOL_CALLS: usize = 1024;

/// Incremental parser for `text/event-stream` (`data:`) payloads.
#[derive(Default)]
pub struct SseParser {
    buf: Vec<u8>,
    data: Vec<String>,
}

impl SseParser {
    /// Create an empty SSE parser.
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed bytes; returns the `data` of every event completed by them.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<String> {
        self.buf.extend_from_slice(bytes);
        let mut out = Vec::new();
        while let Some(nl) = self.buf.iter().position(|&b| b == b'\n') {
            let mut line: Vec<u8> = self.buf.drain(..=nl).collect();
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            let line = String::from_utf8_lossy(&line);
            if line.is_empty() {
                if !self.data.is_empty() {
                    out.push(self.data.join("\n"));
                    self.data.clear();
                }
            } else if let Some(rest) = line.strip_prefix("data:") {
                self.data
                    .push(rest.strip_prefix(' ').unwrap_or(rest).to_string());
            }
            // `event:`, `id:`, `retry:` and `:` comments carry nothing we use.
        }
        out
    }

    /// Whatever event was still open when the stream ended (servers that
    /// omit the final blank line).
    pub fn finish(&mut self) -> Option<String> {
        if !self.buf.is_empty() {
            let rest = std::mem::take(&mut self.buf);
            let line = String::from_utf8_lossy(&rest)
                .trim_end_matches('\r')
                .to_string();
            if let Some(d) = line.strip_prefix("data:") {
                self.data.push(d.strip_prefix(' ').unwrap_or(d).to_string());
            }
        }
        (!self.data.is_empty()).then(|| std::mem::take(&mut self.data).join("\n"))
    }
}

/// One parsed chat-completion chunk.
#[derive(Debug, Default, PartialEq)]
pub struct Chunk {
    /// Incremental assistant text carried by this chunk.
    pub text: String,
    /// Resolved model name reported by the server, if present.
    pub model: Option<String>,
    /// Finish reason reported on the final chunk, if present.
    pub finish_reason: Option<String>,
    /// `data: [DONE]`.
    pub done: bool,
    /// Pieces of tool calls: a call's id and name come once, its arguments
    /// as fragments of JSON text, all keyed by the call's index.
    pub tool_calls: Vec<ToolDelta>,
}

/// One piece of a streamed tool call.
#[derive(Debug, Default, PartialEq)]
pub struct ToolDelta {
    /// Zero-based index identifying which tool call this delta belongs to.
    pub index: usize,
    /// Provider-assigned tool-call identifier, sent on the first delta.
    pub id: Option<String>,
    /// Function name, sent on the first delta.
    pub name: Option<String>,
    /// Fragment of JSON-encoded argument text to append.
    pub arguments: String,
}

/// Tool calls put together from their streamed pieces.
#[derive(Default)]
pub struct ToolCalls(Vec<(String, String, String)>);

impl ToolCalls {
    /// Merge one streamed tool-call delta into the accumulator.
    ///
    /// Returns an error if `d.index >= MAX_TOOL_CALLS` to prevent unbounded
    /// allocations from malformed SSE streams.
    pub fn add(&mut self, d: ToolDelta) -> Result<()> {
        if d.index >= MAX_TOOL_CALLS {
            bail!(
                "tool call index {} exceeds maximum ({MAX_TOOL_CALLS})",
                d.index
            );
        }
        if self.0.len() <= d.index {
            self.0.resize(d.index + 1, Default::default());
        }
        let (id, name, args) = &mut self.0[d.index];
        if let Some(i) = d.id {
            *id = i;
        }
        if let Some(n) = d.name {
            *name = n;
        }
        args.push_str(&d.arguments);
        Ok(())
    }

    /// Start call `index` with its id and name (arguments follow).
    pub fn start(&mut self, index: usize, id: &str, name: &str) -> Result<()> {
        self.add(ToolDelta {
            index,
            id: Some(id.to_string()),
            name: Some(name.to_string()),
            arguments: String::new(),
        })
    }

    /// More of call `index`'s arguments.
    pub fn arguments(&mut self, index: usize, text: &str) -> Result<()> {
        self.add(ToolDelta {
            index,
            arguments: text.to_string(),
            ..Default::default()
        })
    }

    /// The calls, in order. Arguments that are not JSON are an error: the
    /// call cannot be made.
    pub fn finish(self) -> Result<Vec<crate::ToolCall>> {
        self.0
            .into_iter()
            .filter(|(_, name, _)| !name.is_empty())
            .enumerate()
            .map(|(i, (id, name, args))| {
                let arguments = match args.trim() {
                    "" => serde_json::json!({}),
                    a => serde_json::from_str(a).map_err(|e| {
                        anyhow!(
                            "the model's arguments for {name} are not JSON ({e}): {}",
                            clip(a)
                        )
                    })?,
                };
                Ok(crate::ToolCall {
                    id: if id.is_empty() {
                        format!("call_{i}")
                    } else {
                        id
                    },
                    name,
                    arguments,
                })
            })
            .collect()
    }
}

/// Parse one event's data. An `{"error": ...}` object is an error.
pub fn parse_chunk(data: &str) -> Result<Chunk> {
    let data = data.trim();
    if data == "[DONE]" {
        return Ok(Chunk {
            done: true,
            ..Default::default()
        });
    }
    let v: Value = serde_json::from_str(data)
        .map_err(|e| anyhow!("bad stream chunk ({e}): {}", clip(data)))?;
    if let Some(err) = v.get("error") {
        let msg = err
            .get("message")
            .and_then(Value::as_str)
            .map(String::from)
            .unwrap_or_else(|| err.to_string());
        return Err(anyhow!("server error: {msg}"));
    }
    let choice = &v["choices"][0];
    let mut tool_calls = Vec::new();
    if let Some(a) = choice["delta"]["tool_calls"].as_array() {
        for (i, c) in a.iter().enumerate() {
            let index = match c.get("index") {
                None | Some(Value::Null) => i,
                Some(idx) => {
                    let raw = idx
                        .as_u64()
                        .ok_or_else(|| anyhow!("invalid tool call index: {idx}"))?;
                    usize::try_from(raw).map_err(|_| {
                        anyhow!("tool call index {raw} exceeds maximum ({MAX_TOOL_CALLS})")
                    })?
                }
            };
            if index >= MAX_TOOL_CALLS {
                bail!("tool call index {index} exceeds maximum ({MAX_TOOL_CALLS})");
            }
            tool_calls.push(ToolDelta {
                index,
                id: c["id"].as_str().map(String::from),
                name: c["function"]["name"].as_str().map(String::from),
                arguments: c["function"]["arguments"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
            });
        }
    }
    Ok(Chunk {
        text: choice["delta"]["content"]
            .as_str()
            .unwrap_or_default()
            .to_string(),
        model: v["model"].as_str().map(String::from),
        finish_reason: choice["finish_reason"].as_str().map(String::from),
        done: false,
        tool_calls,
    })
}

pub(crate) fn clip(s: &str) -> String {
    let mut t: String = s.chars().take(300).collect();
    if t.len() < s.len() {
        t.push('…');
    }
    t
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_events_across_arbitrary_chunk_boundaries() {
        let stream =
            "data: {\"a\":1}\n\n: keep-alive\n\ndata: x\r\ndata: y\r\n\r\ndata: [DONE]\n\n";
        for step in 1..stream.len() {
            let mut p = SseParser::new();
            let mut got = Vec::new();
            for c in stream.as_bytes().chunks(step) {
                got.extend(p.feed(c));
            }
            assert_eq!(got, ["{\"a\":1}", "x\ny", "[DONE]"], "chunk size {step}");
            assert_eq!(p.finish(), None);
        }
    }

    #[test]
    fn keeps_utf8_split_inside_a_character() {
        let s = "data: {\"t\":\"µ→\"}\n\n".as_bytes();
        let mut p = SseParser::new();
        let mut got = Vec::new();
        for b in s {
            got.extend(p.feed(std::slice::from_ref(b)));
        }
        assert_eq!(got, ["{\"t\":\"µ→\"}"]);
    }

    #[test]
    fn finish_returns_an_unterminated_event() {
        let mut p = SseParser::new();
        assert!(p.feed(b"data: [DONE]").is_empty());
        assert_eq!(p.finish().as_deref(), Some("[DONE]"));
    }

    #[test]
    fn chunk_errors_are_reported() {
        assert!(parse_chunk("{\"error\":{\"message\":\"model not found\"}}")
            .unwrap_err()
            .to_string()
            .contains("model not found"));
        assert!(parse_chunk("not json").is_err());
        assert!(parse_chunk("[DONE]").unwrap().done);
    }

    #[test]
    fn oversized_tool_call_index_is_rejected() {
        let mut calls = ToolCalls::default();
        for bad in [MAX_TOOL_CALLS, 1_000_000_000, usize::MAX] {
            let err = calls
                .add(ToolDelta {
                    index: bad,
                    id: Some("c1".into()),
                    name: Some("ping".into()),
                    arguments: "{}".into(),
                })
                .unwrap_err();
            assert!(err.to_string().contains("exceeds maximum"), "{err}");
        }
        assert!(calls.0.is_empty());

        for raw in ["1000000000", "18446744073709551615", "-1"] {
            let chunk = format!(
                "{{\"choices\":[{{\"delta\":{{\"tool_calls\":[{{\"index\":{raw},\"function\":{{\"name\":\"x\"}}}}]}}}}]}}"
            );
            assert!(parse_chunk(&chunk).is_err(), "index {raw} must fail");
        }
    }
}
