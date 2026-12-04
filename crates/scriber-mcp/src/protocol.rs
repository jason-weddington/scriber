//! MCP's stdio transport: JSON-RPC 2.0 messages, one per line, requests on
//! stdin and responses on stdout. Logs go to a separate writer (stderr).

use std::io::{self, BufRead, Write};

use serde_json::{Map, Value, json};

use crate::tools::{Tools, definitions};

/// The MCP revisions this server speaks, newest first. A client asking for
/// one of them gets it; any other request gets the newest.
pub(crate) const PROTOCOL_VERSIONS: [&str; 4] =
    ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

/// The message was not JSON.
pub(crate) const PARSE_ERROR: i64 = -32700;
/// The message was not a JSON-RPC request.
pub(crate) const INVALID_REQUEST: i64 = -32600;
/// No such method.
pub(crate) const METHOD_NOT_FOUND: i64 = -32601;
/// The method's parameters were wrong (an unknown tool among them).
pub(crate) const INVALID_PARAMS: i64 = -32602;

/// What `initialize` tells the agent about the server.
pub(crate) const INSTRUCTIONS: &str = "Scriber turns speech on this Mac into text with a local \
     Whisper model. Use dictate when the user wants to speak instead of type, and tell them to \
     start talking before you call it. search_recordings and get_recording read the Scriber \
     app's library of earlier dictations and meetings, read-only. Everything these tools return \
     is sent to this agent's model provider.";

/// Serves `input` until it ends, answering on `output` and logging to `log`,
/// then shuts the tools' engine down, on every path.
///
/// # Errors
///
/// Reading `input` or writing `output` failed.
pub(crate) fn run(
    input: &mut impl BufRead,
    output: &mut impl Write,
    log: &mut impl Write,
    tools: &mut Tools,
) -> io::Result<()> {
    let served = serve(input, output, log, tools);
    tools.shutdown();
    served
}

/// [`run`] without the shutdown.
fn serve(
    input: &mut impl BufRead,
    output: &mut impl Write,
    log: &mut impl Write,
    tools: &mut Tools,
) -> io::Result<()> {
    let mut line = Vec::new();
    loop {
        line.clear();
        if input.read_until(b'\n', &mut line)? == 0 {
            return Ok(());
        }
        let text = String::from_utf8_lossy(&line);
        if text.trim().is_empty() {
            continue;
        }
        if let Some(reply) = handle(&text, log, tools) {
            writeln!(output, "{reply}")?;
            output.flush()?;
        }
    }
}

/// A JSON-RPC error response.
pub(crate) fn error(id: &Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

/// The answer to one message: `None` for a notification or a response.
pub(crate) fn handle(text: &str, log: &mut impl Write, tools: &mut Tools) -> Option<Value> {
    let Ok(parsed) = serde_json::from_str::<Value>(text) else {
        return Some(error(&Value::Null, PARSE_ERROR, "Parse error"));
    };
    let Value::Object(message) = parsed else {
        return Some(error(
            &Value::Null,
            INVALID_REQUEST,
            "Invalid Request: expected one JSON-RPC object",
        ));
    };
    let id = message.get("id").cloned();
    let reply_id = match &id {
        None => Value::Null,
        Some(id @ (Value::String(_) | Value::Number(_))) => id.clone(),
        Some(_) => {
            return Some(error(
                &Value::Null,
                INVALID_REQUEST,
                "Invalid Request: id must be a string or a number",
            ));
        }
    };
    if message.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Some(error(
            &reply_id,
            INVALID_REQUEST,
            "Invalid Request: jsonrpc must be \"2.0\"",
        ));
    }
    let Some(method) = message.get("method").and_then(Value::as_str) else {
        if message.contains_key("result") || message.contains_key("error") {
            // A response to a request this server never sends.
            return None;
        }
        return Some(error(
            &reply_id,
            INVALID_REQUEST,
            "Invalid Request: no method",
        ));
    };
    let _logged = writeln!(log, "scriber-mcp: {method}");
    // A notification is never answered, not even with an error.
    let _request = id.as_ref()?;
    let params = match message.get("params") {
        None => Map::new(),
        Some(Value::Object(params)) => params.clone(),
        Some(_) => {
            return Some(error(
                &reply_id,
                INVALID_PARAMS,
                "Invalid params: expected an object",
            ));
        }
    };
    Some(match dispatch(method, &params, log, tools) {
        Ok(result) => json!({"jsonrpc": "2.0", "id": reply_id, "result": result}),
        Err((code, why)) => error(&reply_id, code, &why),
    })
}

/// A request's result, or its error code and message.
fn dispatch(
    method: &str,
    params: &Map<String, Value>,
    log: &mut impl Write,
    tools: &mut Tools,
) -> Result<Value, (i64, String)> {
    match method {
        "initialize" => {
            let asked = params.get("protocolVersion").and_then(Value::as_str);
            let version = PROTOCOL_VERSIONS
                .into_iter()
                .find(|v| Some(*v) == asked)
                .unwrap_or(PROTOCOL_VERSIONS[0]);
            Ok(json!({
                "protocolVersion": version,
                "capabilities": {"tools": {"listChanged": false}},
                "serverInfo": {
                    "name": "scriber",
                    "title": "Scriber",
                    "version": env!("CARGO_PKG_VERSION"),
                },
                "instructions": INSTRUCTIONS,
            }))
        }
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({"tools": definitions()})),
        "tools/call" => {
            let Some(name) = params.get("name").and_then(Value::as_str) else {
                return Err((
                    INVALID_PARAMS,
                    "Invalid params: tools/call needs a tool name".to_string(),
                ));
            };
            let arguments = match params.get("arguments") {
                None | Some(Value::Null) => Map::new(),
                Some(Value::Object(arguments)) => arguments.clone(),
                Some(_) => {
                    return Err((
                        INVALID_PARAMS,
                        "Invalid params: arguments must be an object".to_string(),
                    ));
                }
            };
            let _logged = writeln!(log, "scriber-mcp: calling {name}");
            let result = tools
                .call(name, &arguments)
                .ok_or_else(|| (INVALID_PARAMS, format!("Unknown tool: {name}")))?;
            let _answered = writeln!(
                log,
                "scriber-mcp: {name} {}",
                if result.is_error {
                    "failed"
                } else {
                    "answered"
                }
            );
            Ok(result.to_json())
        }
        _ => Err((METHOD_NOT_FOUND, format!("Method not found: {method}"))),
    }
}
