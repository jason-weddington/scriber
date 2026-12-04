//! The three tools: their definitions for `tools/list`, their arguments, and
//! the dispatch of `tools/call`.

use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::dictate::{
    DEFAULT_MAX_SECONDS, DEFAULT_SILENCE_MS, Dictator, MAX_MAX_SECONDS, MAX_SILENCE_MS,
    MIN_MAX_SECONDS, MIN_SILENCE_MS, Opener, Request,
};
use crate::library::{DEFAULT_LIMIT, Library, MAX_LIMIT};
use crate::paths::Paths;

/// Said in every tool's description: where a tool's answer goes.
pub(crate) const PRIVACY: &str = "Privacy: the text this tool returns is sent to this agent's \
     model provider, like any other tool result.";

/// What one tool call answers: one text block, and whether it is a tool
/// execution error the model can act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ToolResult {
    /// The text the agent reads.
    pub(crate) text: String,
    /// Whether the call failed (MCP's `isError`).
    pub(crate) is_error: bool,
}

impl ToolResult {
    /// A successful answer.
    pub(crate) fn ok(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            is_error: false,
        }
    }

    /// A failed one, saying why.
    pub(crate) fn error(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            is_error: true,
        }
    }

    /// As MCP's `CallToolResult`.
    pub(crate) fn to_json(&self) -> Value {
        json!({
            "content": [{"type": "text", "text": self.text}],
            "isError": self.is_error,
        })
    }
}

/// The tools' definitions, in a fixed order, for `tools/list`.
pub(crate) fn definitions() -> Value {
    json!([dictate_tool(), search_tool(), get_tool()])
}

/// `dictate`'s definition.
fn dictate_tool() -> Value {
    json!({
            "name": "dictate",
            "title": "Dictate with Scriber",
            "description": format!(
                "Records the user speaking into this Mac's microphone and returns what they \
                 said as text, transcribed on the Mac by Scriber's local Whisper model. \
                 BEFORE calling it, tell the user to start talking as soon as it begins and \
                 that it stops by itself once they pause (silence_ms of silence after some \
                 speech) or after max_seconds. The call blocks until then. The first call \
                 makes macOS ask for microphone access for the terminal app running this CLI. \
                 Pass `terms` (names and jargon to spell right) and, with `cleanup`, \
                 `context` (recent conversation text whose jargon the local cleanup model \
                 should spell right). {PRIVACY}"
            ),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "silence_ms": {
                        "type": "integer",
                        "minimum": MIN_SILENCE_MS,
                        "maximum": MAX_SILENCE_MS,
                        "default": DEFAULT_SILENCE_MS,
                        "description": "Stop after this many milliseconds of silence following some speech."
                    },
                    "max_seconds": {
                        "type": "integer",
                        "minimum": MIN_MAX_SECONDS,
                        "maximum": MAX_MAX_SECONDS,
                        "default": DEFAULT_MAX_SECONDS,
                        "description": "Stop after this many seconds in any case."
                    },
                    "context": {
                        "type": "string",
                        "description": "Recent conversation text, oldest first, so the cleanup pass spells its jargon right."
                    },
                    "terms": {
                        "type": "array",
                        "items": {"type": "string"},
                        "description": "Words to spell exactly so: project, people and tool names, most important first."
                    },
                    "cleanup": {
                        "type": "boolean",
                        "default": false,
                        "description": "Tidy the transcript with the user's local Ollama model (it stays on the Mac)."
                    }
                },
                "additionalProperties": false
            },
            "annotations": {"readOnlyHint": false, "destructiveHint": false, "openWorldHint": false}
    })
}

/// `search_recordings`' definition.
fn search_tool() -> Value {
    json!({
            "name": "search_recordings",
            "title": "Search Scriber recordings",
            "description": format!(
                "Searches the Scriber app's library of recordings on this Mac (dictations and \
                 meetings), newest first, for words in their summary or transcript; an empty \
                 query lists the newest. Answers each recording's id, title (its local start \
                 time), kind and one-sentence summary; pass the id to get_recording for the \
                 transcript. Read-only. {PRIVACY}"
            ),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "default": "",
                        "description": "Words to look for, any case; empty for the newest recordings."
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_LIMIT,
                        "default": DEFAULT_LIMIT,
                        "description": "At most this many recordings."
                    }
                },
                "additionalProperties": false
            },
            "annotations": {"readOnlyHint": true, "openWorldHint": false}
    })
}

/// `get_recording`'s definition.
fn get_tool() -> Value {
    json!({
            "name": "get_recording",
            "title": "Get a Scriber recording",
            "description": format!(
                "Returns one recording from the Scriber app's library on this Mac by the id \
                 search_recordings gave: its transcript, and its notes when it is a meeting. \
                 Read-only. {PRIVACY}"
            ),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {
                        "type": "string",
                        "description": "The recording's id, like 20261026-140309."
                    }
                },
                "required": ["id"],
                "additionalProperties": false
            },
            "annotations": {"readOnlyHint": true, "openWorldHint": false}
    })
}

/// The tools over the app's library and a lazily opened engine.
pub(crate) struct Tools {
    /// The desktop app's library, read-only.
    library: Library,
    /// The dictation engine, opened on the first `dictate`.
    dictator: Dictator,
}

impl Tools {
    /// The tools for these folders, opening the engine with `opener`.
    pub(crate) fn new(paths: Paths, opener: Opener) -> Self {
        Self {
            library: Library::new(paths.app.clone()),
            dictator: Dictator::new(paths, opener),
        }
    }

    /// Calls tool `name` with `args`; `None` when there is no such tool.
    pub(crate) fn call(&mut self, name: &str, args: &Map<String, Value>) -> Option<ToolResult> {
        let result = match name {
            "dictate" => dictate_request(args).map(|request| self.dictator.dictate(&request)),
            "search_recordings" => {
                search_args(args).map(|(query, limit)| self.library.search(&query, limit))
            }
            "get_recording" => text(args, "id")
                .and_then(|id| id.ok_or_else(|| "get_recording needs an `id`.".to_string()))
                .map(|id| self.library.get(&id)),
            _ => return None,
        };
        Some(result.unwrap_or_else(ToolResult::error))
    }

    /// Shuts the engine down if it was opened.
    pub(crate) fn shutdown(&mut self) {
        self.dictator.shutdown();
    }
}

/// `dictate`'s arguments, with the two durations clamped to their bounds.
pub(crate) fn dictate_request(args: &Map<String, Value>) -> Result<Request, String> {
    let silence = clamped(
        args,
        "silence_ms",
        DEFAULT_SILENCE_MS,
        MIN_SILENCE_MS,
        MAX_SILENCE_MS,
    )?;
    let max = clamped(
        args,
        "max_seconds",
        DEFAULT_MAX_SECONDS,
        MIN_MAX_SECONDS,
        MAX_MAX_SECONDS,
    )?;
    let terms = match args.get("terms") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| item.as_str().map(str::to_string))
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| "`terms` must be an array of strings.".to_string())?,
        Some(_) => return Err("`terms` must be an array of strings.".to_string()),
    };
    let cleanup = match args.get("cleanup") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err("`cleanup` must be true or false.".to_string()),
    };
    Ok(Request {
        silence: Duration::from_millis(silence),
        max: Duration::from_secs(max),
        context: text(args, "context")?,
        terms,
        cleanup,
    })
}

/// `search_recordings`' query (trimmed, empty by default) and limit.
pub(crate) fn search_args(args: &Map<String, Value>) -> Result<(String, usize), String> {
    let query = text(args, "query")?.unwrap_or_default();
    let limit = match args.get("limit") {
        None | Some(Value::Null) => DEFAULT_LIMIT,
        Some(value) => value
            .as_u64()
            .filter(|n| (1..=MAX_LIMIT).contains(n))
            .ok_or_else(|| format!("`limit` must be a whole number from 1 to {MAX_LIMIT}."))?,
    };
    let limit = usize::try_from(limit).unwrap_or(usize::MAX);
    Ok((query.trim().to_string(), limit))
}

/// The string argument `name`, if given.
fn text(args: &Map<String, Value>, name: &str) -> Result<Option<String>, String> {
    match args.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(format!("`{name}` must be a string.")),
    }
}

/// The whole-number argument `name`, `default` when absent, clamped to
/// `min..=max`.
fn clamped(
    args: &Map<String, Value>,
    name: &str,
    default: u64,
    min: u64,
    max: u64,
) -> Result<u64, String> {
    match args.get(name) {
        None | Some(Value::Null) => Ok(default),
        Some(value) => value
            .as_u64()
            .map(|n| n.clamp(min, max))
            .ok_or_else(|| format!("`{name}` must be a whole number from {min} to {max}.")),
    }
}
