//! In-process tests for `scriber-mcp`: the JSON-RPC loop over in-memory
//! streams, the tools' arguments, the read-only library over a temporary app
//! folder, and `dictate` over a real `Engine` with fake adapters and a
//! `StreamRecorder` for the microphone.

mod fakes;

use std::collections::BTreeMap;
use std::io::{BufReader, Cursor};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use scriber_core::store;
use scriber_engine::{
    ClaudeSource, CleanupBackend, EngineError, EntryKind, Event, Files, ModelSource,
};
use serde_json::{Map, Value, json};

use crate::dictate::{
    DEFAULT_MAX_SECONDS, DEFAULT_SILENCE_MS, DOWNLOADING, Dictator, HIT_LIMIT, MAX_MAX_SECONDS,
    MAX_SILENCE_MS, MICROPHONE_HINT, MIN_MAX_SECONDS, MIN_SILENCE_MS, MODEL_MISSING, NO_SPEECH,
    Request, SPEECH_LEVEL, Stop, listen,
};
use crate::library::{DEFAULT_LIMIT, Library, MAX_LIMIT, READ_ONLY, ReadOnly, kind_name};
use crate::paths::{APP_ID, MCP_ID, Paths};
use crate::protocol::{
    INSTRUCTIONS, INVALID_PARAMS, INVALID_REQUEST, METHOD_NOT_FOUND, PARSE_ERROR,
    PROTOCOL_VERSIONS, handle, run,
};
use crate::tests::fakes::{Broken, CLEANED, HEARD, Harness, Output, Voice, locked};
use crate::tools::{PRIVACY, ToolResult, Tools, definitions, dictate_request, search_args};

// ---- helpers -----------------------------------------------------------------

/// Tools over a harness whose engine is never opened.
fn idle_tools() -> (Harness, Tools) {
    let harness = Harness::new();
    let tools = harness.tools();
    (harness, tools)
}

/// The reply to one raw message line, and what was logged.
fn reply(tools: &mut Tools, line: &str) -> (Option<Value>, String) {
    let mut log = Vec::new();
    let answer = handle(line, &mut log, tools);
    (answer, String::from_utf8(log).unwrap())
}

/// The reply to request `method` with `params` and id 7.
fn request(tools: &mut Tools, method: &str, params: Value) -> Value {
    let mut line = json!({"jsonrpc": "2.0", "id": 7, "method": method});
    line["params"] = params;
    reply(tools, &line.to_string()).0.unwrap()
}

/// The result of calling tool `name` with `arguments`.
fn call(tools: &mut Tools, name: &str, arguments: Value) -> Value {
    let mut params = json!({"name": name});
    params["arguments"] = arguments;
    let answer = request(tools, "tools/call", params);
    answer["result"].clone()
}

/// A tool result's text.
fn text(result: &Value) -> String {
    result["content"][0]["text"].as_str().unwrap().to_string()
}

/// An error response's code and message.
fn error_of(answer: &Value) -> (i64, String) {
    (
        answer["error"]["code"].as_i64().unwrap(),
        answer["error"]["message"].as_str().unwrap().to_string(),
    )
}

fn args(value: Value) -> Map<String, Value> {
    let Value::Object(map) = value else {
        panic!("not an object: {value}");
    };
    map
}

/// A dictation request with these limits and nothing else.
fn quick(silence_ms: u64, max_ms: u64) -> Request {
    Request {
        silence: Duration::from_millis(silence_ms),
        max: Duration::from_millis(max_ms),
        context: None,
        terms: Vec::new(),
        cleanup: false,
    }
}

/// Polls `done` for up to five seconds.
fn eventually(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now().checked_add(Duration::from_secs(5)).unwrap();
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(10));
    }
}

/// Writes a library entry into the app folder `root`.
fn entry(
    root: &Path,
    id: &str,
    summary: &str,
    kind: Option<&str>,
    transcript: Option<&str>,
    notes: Option<&str>,
) {
    let folder = root.join("library").join(id);
    std::fs::create_dir_all(&folder).unwrap();
    let mut json = json!({"id": id, "title": format!("title of {id}"), "summary": summary});
    if let Some(kind) = kind {
        json["kind"] = json!(kind);
    }
    std::fs::write(folder.join("entry.json"), json.to_string()).unwrap();
    if let Some(transcript) = transcript {
        std::fs::write(folder.join("transcript.txt"), transcript).unwrap();
    }
    if let Some(notes) = notes {
        std::fs::write(folder.join("notes.md"), notes).unwrap();
    }
}

/// Every file under `root` with its bytes, and every folder.
fn tree(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    let mut found = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for item in std::fs::read_dir(&dir).unwrap() {
            let path = item.unwrap().path();
            if path.is_dir() {
                let _old = found.insert(path.clone(), None);
                stack.push(path);
            } else {
                let _old = found.insert(path.clone(), Some(std::fs::read(&path).unwrap()));
            }
        }
    }
    found
}

/// The app folder of a harness with three entries: a dictation, a meeting
/// with notes, and a newer meeting without.
fn stocked() -> Harness {
    let harness = Harness::new();
    let app = &harness.paths.app;
    entry(
        app,
        "20261026-090000",
        "Groceries for the week.",
        None,
        Some("Milk, eggs and a kb_search demo.\n\n"),
        None,
    );
    entry(
        app,
        "20261026-100000",
        "Planning sync.",
        Some("meeting"),
        Some("Me: Ship it.\nOthers: Agreed.\n"),
        Some("## Summary\nShip on Friday.\n\n"),
    );
    entry(
        app,
        "20261026-100000-2",
        "Retro.",
        Some("meeting"),
        Some("Me: Went well."),
        None,
    );
    harness
}

/// Runs `listen` on its own thread, failing the test if it has not answered
/// well after `max`, so a mutant that never stops fails instead of hanging.
fn timed_listen(levels: mpsc::Receiver<f64>, silence: Duration, max: Duration) -> (Stop, Duration) {
    let (tx, rx) = mpsc::channel();
    let _thread = thread::spawn(move || {
        let start = Instant::now();
        let stop = listen(&levels, silence, max);
        let _sent = tx.send((stop, start.elapsed()));
    });
    rx.recv_timeout(max.saturating_add(Duration::from_secs(5)))
        .expect("listen never stopped")
}

// ---- protocol ------------------------------------------------------------------

#[test]
fn initialize_answers_the_asked_version_when_supported() {
    let (_h, mut tools) = idle_tools();
    for version in PROTOCOL_VERSIONS {
        let answer = request(
            &mut tools,
            "initialize",
            json!({"protocolVersion": version}),
        );
        assert_eq!(answer["jsonrpc"], "2.0", "jsonrpc");
        assert_eq!(answer["id"], 7, "id");
        assert_eq!(answer["result"]["protocolVersion"], version, "{version}");
    }
    assert_eq!(PROTOCOL_VERSIONS[1], "2025-06-18", "the required versions");
    assert_eq!(PROTOCOL_VERSIONS[2], "2025-03-26", "the required versions");
}

#[test]
fn initialize_answers_the_newest_version_otherwise() {
    let (_h, mut tools) = idle_tools();
    for params in [
        json!({"protocolVersion": "1999-01-01"}),
        json!({}),
        json!({"protocolVersion": 3}),
    ] {
        let answer = request(&mut tools, "initialize", params);
        assert_eq!(
            answer["result"]["protocolVersion"], PROTOCOL_VERSIONS[0],
            "newest"
        );
    }
    let line = r#"{"jsonrpc":"2.0","id":"a","method":"initialize"}"#;
    let answer = reply(&mut tools, line).0.unwrap();
    assert_eq!(answer["id"], "a", "a string id is echoed");
    let result = &answer["result"];
    assert_eq!(result["protocolVersion"], PROTOCOL_VERSIONS[0], "no params");
    assert_eq!(result["serverInfo"]["name"], "scriber", "name");
    assert_eq!(
        result["serverInfo"]["version"],
        env!("CARGO_PKG_VERSION"),
        "version"
    );
    assert_eq!(
        result["capabilities"],
        json!({"tools": {"listChanged": false}}),
        "capabilities"
    );
    assert_eq!(result["instructions"], INSTRUCTIONS, "instructions");
    assert!(
        INSTRUCTIONS.contains("model provider"),
        "privacy in the instructions"
    );
}

#[test]
fn the_error_codes_are_json_rpcs() {
    assert_eq!(
        (
            PARSE_ERROR,
            INVALID_REQUEST,
            METHOD_NOT_FOUND,
            INVALID_PARAMS
        ),
        (-32700, -32600, -32601, -32602),
        "codes"
    );
}

#[test]
fn ping_answers_an_empty_object() {
    let (_h, mut tools) = idle_tools();
    assert_eq!(
        request(&mut tools, "ping", json!({}))["result"],
        json!({}),
        "ping"
    );
}

#[test]
fn tools_list_has_the_three_tools_in_order_with_the_privacy_note() {
    let (_h, mut tools) = idle_tools();
    let listed = request(&mut tools, "tools/list", json!({}))["result"]["tools"].clone();
    assert_eq!(listed, definitions(), "the definitions");
    let names: Vec<&str> = listed
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        ["dictate", "search_recordings", "get_recording"],
        "names"
    );
    for tool in listed.as_array().unwrap() {
        let description = tool["description"].as_str().unwrap();
        assert!(description.contains(PRIVACY), "privacy: {description}");
        assert_eq!(tool["inputSchema"]["type"], "object", "schema");
    }
    assert!(PRIVACY.contains("model provider"), "says where it goes");
    let dictate = listed[0]["description"].as_str().unwrap();
    assert!(
        dictate.contains("tell the user to start talking"),
        "{dictate}"
    );
    assert!(dictate.contains("microphone access"), "{dictate}");
    let schema = &listed[0]["inputSchema"]["properties"];
    assert_eq!(schema["silence_ms"]["minimum"], MIN_SILENCE_MS, "min");
    assert_eq!(schema["silence_ms"]["maximum"], MAX_SILENCE_MS, "max");
    assert_eq!(schema["max_seconds"]["maximum"], MAX_MAX_SECONDS, "max");
    assert_eq!(
        listed[2]["inputSchema"]["required"],
        json!(["id"]),
        "id required"
    );
    assert_eq!(
        listed[1]["inputSchema"]["properties"]["limit"]["maximum"], MAX_LIMIT,
        "limit"
    );
}

#[test]
fn malformed_messages_get_json_rpc_errors() {
    let (_h, mut tools) = idle_tools();
    let cases = [
        ("not json", PARSE_ERROR, Value::Null),
        ("[1, 2]", INVALID_REQUEST, Value::Null),
        (
            r#"{"jsonrpc":"2.0","id":true,"method":"ping"}"#,
            INVALID_REQUEST,
            Value::Null,
        ),
        (
            r#"{"jsonrpc":"2.0","id":null,"method":"ping"}"#,
            INVALID_REQUEST,
            Value::Null,
        ),
        (r#"{"id":4,"method":"ping"}"#, INVALID_REQUEST, json!(4)),
        (
            r#"{"jsonrpc":"1.0","id":4,"method":"ping"}"#,
            INVALID_REQUEST,
            json!(4),
        ),
        (r#"{"jsonrpc":"2.0","id":4}"#, INVALID_REQUEST, json!(4)),
        (
            r#"{"jsonrpc":"2.0","id":4,"method":5}"#,
            INVALID_REQUEST,
            json!(4),
        ),
        (
            r#"{"jsonrpc":"2.0","id":4,"method":"nope"}"#,
            METHOD_NOT_FOUND,
            json!(4),
        ),
        (
            r#"{"jsonrpc":"2.0","id":4,"method":"ping","params":[1]}"#,
            INVALID_PARAMS,
            json!(4),
        ),
    ];
    for (line, code, id) in cases {
        let answer = reply(&mut tools, line).0.unwrap();
        assert_eq!(answer["jsonrpc"], "2.0", "{line}");
        assert_eq!(answer["id"], id, "{line}");
        assert_eq!(error_of(&answer).0, code, "{line}");
        assert!(answer.get("result").is_none(), "{line}");
    }
    let answer = reply(&mut tools, r#"{"jsonrpc":"2.0","id":4,"method":"nope"}"#)
        .0
        .unwrap();
    assert_eq!(error_of(&answer).1, "Method not found: nope", "message");
}

#[test]
fn notifications_and_responses_are_never_answered() {
    let (_h, mut tools) = idle_tools();
    let (answer, log) = reply(
        &mut tools,
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
    );
    assert_eq!(answer, None, "initialized");
    assert_eq!(log, "scriber-mcp: notifications/initialized\n", "logged");
    let silent = [
        r#"{"jsonrpc":"2.0","method":"no/such/thing"}"#,
        r#"{"jsonrpc":"2.0","method":"tools/call","params":7}"#,
        r#"{"jsonrpc":"2.0","id":3,"result":{}}"#,
        r#"{"jsonrpc":"2.0","id":3,"error":{"code":1,"message":"x"}}"#,
    ];
    for line in silent {
        assert_eq!(reply(&mut tools, line).0, None, "{line}");
    }
}

#[test]
fn tools_call_checks_its_params() {
    let (h, mut tools) = idle_tools();
    let cases = [
        (json!({}), "Invalid params: tools/call needs a tool name"),
        (
            json!({"name": 3}),
            "Invalid params: tools/call needs a tool name",
        ),
        (
            json!({"name": "dictate", "arguments": [1]}),
            "Invalid params: arguments must be an object",
        ),
        (
            json!({"name": "dictate", "arguments": "x"}),
            "Invalid params: arguments must be an object",
        ),
        (json!({"name": "nope"}), "Unknown tool: nope"),
    ];
    for (params, message) in cases {
        let answer = request(&mut tools, "tools/call", params.clone());
        assert_eq!(
            error_of(&answer),
            (INVALID_PARAMS, message.to_string()),
            "{params}"
        );
    }
    // Missing and null arguments are an empty object.
    for params in [
        json!({"name": "search_recordings"}),
        json!({"name": "search_recordings", "arguments": null}),
    ] {
        let answer = request(&mut tools, "tools/call", params);
        assert_eq!(answer["result"]["isError"], false, "searched");
    }
    assert_eq!(h.opens(), 0, "no engine for argument errors");
}

#[test]
fn tool_calls_are_logged_with_their_outcome() {
    let (_h, mut tools) = idle_tools();
    let line = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "get_recording", "arguments": {"id": "x"}}});
    let (answer, log) = reply(&mut tools, &line.to_string());
    assert_eq!(answer.unwrap()["result"]["isError"], true, "failed");
    assert_eq!(
        log,
        "scriber-mcp: tools/call\nscriber-mcp: calling get_recording\nscriber-mcp: get_recording failed\n",
        "log"
    );
    let search = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "search_recordings"}});
    let (_answer, searched) = reply(&mut tools, &search.to_string());
    assert!(
        searched.ends_with("scriber-mcp: search_recordings answered\n"),
        "{searched}"
    );
}

#[test]
fn tool_results_are_mcp_call_tool_results() {
    assert_eq!(
        ToolResult::ok("hi").to_json(),
        json!({"content": [{"type": "text", "text": "hi"}], "isError": false}),
        "ok"
    );
    assert_eq!(
        ToolResult::error("no").to_json(),
        json!({"content": [{"type": "text", "text": "no"}], "isError": true}),
        "error"
    );
}

#[test]
fn run_answers_each_request_on_its_own_flushed_line_until_eof() {
    let (h, mut tools) = idle_tools();
    let mut input = Vec::new();
    input.extend_from_slice(br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#);
    input.extend_from_slice(b"\n\n   \n");
    input.extend_from_slice(br#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
    input.extend_from_slice(b"\n");
    input.extend_from_slice(b"\xff\xfe not utf-8\n");
    input.extend_from_slice(br#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#);
    input.extend_from_slice(b"\n");
    // The last line needs no newline.
    input.extend_from_slice(br#"{"jsonrpc":"2.0","id":3,"method":"ping"}"#);
    let mut output = Output::default();
    let mut log = Vec::new();
    run(&mut Cursor::new(input), &mut output, &mut log, &mut tools).unwrap();
    let written = output.text();
    assert_eq!(
        *locked(&output.flushed),
        written.len(),
        "every reply flushed"
    );
    let lines: Vec<Value> = written
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 4, "{written}");
    assert!(written.ends_with('\n'), "newline-terminated");
    assert_eq!(lines[0]["id"], 1, "initialize");
    assert_eq!(error_of(&lines[1]).0, PARSE_ERROR, "the bad bytes");
    assert_eq!(lines[2]["id"], 2, "tools/list");
    assert_eq!(lines[3]["id"], 3, "ping");
    let log = String::from_utf8(log).unwrap();
    assert!(log.contains("scriber-mcp: initialize\n"), "{log}");
    assert_eq!(h.opens(), 0, "nothing opened the engine");
}

#[test]
fn run_reports_a_failed_read() {
    let (h, mut tools) = idle_tools();
    let mut output = Output::default();
    let failed = run(
        &mut BufReader::new(Broken),
        &mut output,
        &mut Vec::new(),
        &mut tools,
    );
    assert_eq!(failed.unwrap_err().to_string(), "stdin failed", "the error");
    assert_eq!(h.opens(), 0, "no engine");
}

#[test]
fn run_shuts_the_engine_down_at_eof() {
    let harness = Harness::new();
    let mut tools = harness.tools();
    let line = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "dictate", "arguments": {"max_seconds": 1}}});
    let mut output = Output::default();
    let mut log = Vec::new();
    let voice = Voice::speak(&harness.recorder, u64::MAX);
    run(
        &mut Cursor::new(format!("{line}\n")),
        &mut output,
        &mut log,
        &mut tools,
    )
    .unwrap();
    drop(voice);
    let answer: Value = serde_json::from_str(output.text().trim()).unwrap();
    assert_eq!(
        text(&answer["result"]),
        format!("{HEARD}{HIT_LIMIT}"),
        "dictated"
    );
    assert_eq!(answer["result"]["isError"], false, "ok");
    let log = String::from_utf8(log).unwrap();
    assert!(log.contains("scriber-mcp: dictate answered\n"), "{log}");
    assert_eq!(
        harness.engine().record().unwrap_err(),
        EngineError::ShutDown,
        "shut down"
    );
}

#[test]
fn run_shuts_the_engine_down_when_writing_fails() {
    let harness = Harness::new();
    let mut tools = harness.tools();
    let line = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "dictate", "arguments": {"max_seconds": 0, "silence_ms": 0}}});
    let mut output = Output {
        broken: true,
        ..Output::default()
    };
    let failed = run(
        &mut Cursor::new(format!("{line}\n")),
        &mut output,
        &mut Vec::new(),
        &mut tools,
    );
    assert_eq!(failed.unwrap_err().to_string(), "broken pipe", "the error");
    assert_eq!(
        harness.engine().record().unwrap_err(),
        EngineError::ShutDown,
        "shut down"
    );
}

// ---- arguments -----------------------------------------------------------------

#[test]
fn dictate_arguments_default_and_clamp() {
    let defaults = dictate_request(&args(json!({}))).unwrap();
    assert_eq!(
        defaults,
        Request {
            silence: Duration::from_millis(DEFAULT_SILENCE_MS),
            max: Duration::from_secs(DEFAULT_MAX_SECONDS),
            context: None,
            terms: Vec::new(),
            cleanup: false,
        },
        "defaults"
    );
    assert_eq!(
        (DEFAULT_SILENCE_MS, DEFAULT_MAX_SECONDS),
        (2500, 120),
        "the documented defaults"
    );
    assert_eq!(
        (
            MIN_SILENCE_MS,
            MAX_SILENCE_MS,
            MIN_MAX_SECONDS,
            MAX_MAX_SECONDS
        ),
        (1000, 10_000, 1, 600),
        "bounds"
    );
    let nulls = json!({"silence_ms": null, "max_seconds": null, "context": null, "terms": null, "cleanup": null});
    assert_eq!(
        dictate_request(&args(nulls)).unwrap(),
        defaults,
        "nulls are absent"
    );
    for (given, silence) in [
        (0, 1000),
        (999, 1000),
        (1000, 1000),
        (1001, 1001),
        (10_000, 10_000),
        (10_001, 10_000),
    ] {
        let request = dictate_request(&args(json!({"silence_ms": given}))).unwrap();
        assert_eq!(
            request.silence,
            Duration::from_millis(silence),
            "silence {given}"
        );
    }
    for (given, max) in [(0, 1), (1, 1), (2, 2), (600, 600), (601, 600)] {
        let request = dictate_request(&args(json!({"max_seconds": given}))).unwrap();
        assert_eq!(request.max, Duration::from_secs(max), "max {given}");
    }
    let full =
        json!({"context": "We ship kb_search.", "terms": ["Vortac", "GTD"], "cleanup": true});
    let request = dictate_request(&args(full)).unwrap();
    assert_eq!(
        request.context.as_deref(),
        Some("We ship kb_search."),
        "context"
    );
    assert_eq!(request.terms, ["Vortac", "GTD"], "terms");
    assert!(request.cleanup, "cleanup");
}

#[test]
fn bad_dictate_arguments_are_tool_errors() {
    let cases = [
        (
            json!({"silence_ms": "2"}),
            "`silence_ms` must be a whole number from 1000 to 10000.",
        ),
        (
            json!({"silence_ms": -5}),
            "`silence_ms` must be a whole number from 1000 to 10000.",
        ),
        (
            json!({"max_seconds": 1.5}),
            "`max_seconds` must be a whole number from 1 to 600.",
        ),
        (
            json!({"terms": "Vortac"}),
            "`terms` must be an array of strings.",
        ),
        (
            json!({"terms": ["a", 1]}),
            "`terms` must be an array of strings.",
        ),
        (
            json!({"cleanup": "yes"}),
            "`cleanup` must be true or false.",
        ),
        (json!({"context": 4}), "`context` must be a string."),
    ];
    for (given, message) in cases {
        assert_eq!(
            dictate_request(&args(given.clone())),
            Err(message.to_string()),
            "{given}"
        );
    }
    let harness = Harness::new();
    let mut tools = harness.tools();
    let result = call(&mut tools, "dictate", json!({"cleanup": 1}));
    assert_eq!(result["isError"], true, "a tool error");
    assert_eq!(
        text(&result),
        "`cleanup` must be true or false.",
        "says why"
    );
    assert_eq!(harness.opens(), 0, "no engine opened");
}

#[test]
fn search_arguments_default_trim_and_bound() {
    assert_eq!(
        search_args(&args(json!({}))),
        Ok((String::new(), 10)),
        "defaults"
    );
    assert_eq!((DEFAULT_LIMIT, MAX_LIMIT), (10, 50), "documented");
    let given = json!({"query": "  milk  ", "limit": null});
    assert_eq!(
        search_args(&args(given)),
        Ok(("milk".to_string(), 10)),
        "trimmed"
    );
    for limit in [1, 50] {
        assert_eq!(
            search_args(&args(json!({"limit": limit}))),
            Ok((String::new(), usize::try_from(limit).unwrap())),
            "{limit}"
        );
    }
    for limit in [json!(0), json!(51), json!("5"), json!(-1)] {
        assert_eq!(
            search_args(&args(json!({"limit": limit}))),
            Err("`limit` must be a whole number from 1 to 50.".to_string()),
            "{limit}"
        );
    }
    assert_eq!(
        search_args(&args(json!({"query": 1}))),
        Err("`query` must be a string.".to_string()),
        "query"
    );
}

#[test]
fn get_recording_needs_a_string_id() {
    let (_h, mut tools) = idle_tools();
    for arguments in [json!({}), json!({"id": null})] {
        let result = call(&mut tools, "get_recording", arguments);
        assert_eq!(result["isError"], true, "error");
        assert_eq!(text(&result), "get_recording needs an `id`.", "says so");
    }
    let result = call(&mut tools, "get_recording", json!({"id": 5}));
    assert_eq!(text(&result), "`id` must be a string.", "type");
    assert!(tools.call("nope", &Map::new()).is_none(), "no such tool");
}

// ---- library -------------------------------------------------------------------

#[test]
fn the_read_only_folder_refuses_every_change() {
    let home = tempfile::TempDir::new().unwrap();
    std::fs::write(home.path().join("a.txt"), b"a").unwrap();
    let files = ReadOnly::new(home.path().to_path_buf());
    let refused = Err(scriber_engine::PortError(READ_ONLY.to_string()));
    assert_eq!(files.write("b.txt", b"b"), refused, "write");
    assert_eq!(files.remove("a.txt"), refused, "remove");
    assert_eq!(files.append("a.txt", b"x"), refused, "append");
    assert_eq!(files.rename("a.txt", "c.txt"), refused, "rename");
    assert_eq!(files.trash("library"), refused, "trash");
    assert_eq!(files.move_folder("library", "x"), refused, "move");
    assert_eq!(files.reveal("a.txt"), refused, "reveal");
    assert_eq!(files.open_url("https://example.com"), refused, "open");
    assert_eq!(files.read("a.txt").unwrap(), b"a", "reads");
    assert_eq!(files.list("").unwrap(), ["a.txt"], "lists");
    assert_eq!(
        files.list("missing").unwrap(),
        Vec::<String>::new(),
        "missing lists empty"
    );
    assert!(!home.path().join("missing").exists(), "and is not made");
    assert!(files.list("a.txt").is_err(), "a file is not a folder");
    assert_eq!(
        std::fs::read(home.path().join("a.txt")).unwrap(),
        b"a",
        "unchanged"
    );
    assert!(!home.path().join("b.txt").exists(), "nothing written");
}

#[test]
fn search_over_a_missing_library_makes_nothing() {
    let harness = Harness::without_model();
    let mut tools = harness.tools();
    let result = call(&mut tools, "search_recordings", json!({}));
    assert_eq!(
        text(&result),
        "The Scriber library has no recordings.",
        "empty"
    );
    assert_eq!(result["isError"], false, "not an error");
    let none = call(&mut tools, "search_recordings", json!({"query": "milk"}));
    assert_eq!(text(&none), "No recordings match \"milk\".", "no match");
    assert!(!harness.paths.app.exists(), "the app folder is not made");
}

#[test]
fn search_lists_the_newest_first_by_summary_or_transcript() {
    let harness = stocked();
    let library = Library::new(harness.paths.app.clone());
    assert_eq!(
        library.search("", 10).text,
        "3 recordings, newest first (id | started | kind | summary):\n\
         20261026-100000-2 | title of 20261026-100000-2 | meeting | Retro.\n\
         20261026-100000 | title of 20261026-100000 | meeting | Planning sync.\n\
         20261026-090000 | title of 20261026-090000 | dictation | Groceries for the week.\n",
        "all"
    );
    assert_eq!(
        library.search("", 3).text,
        library.search("", 10).text,
        "a limit of exactly the count shows them all"
    );
    assert_eq!(
        library.search("", 2).text,
        "The newest 2 of 3 recordings (id | started | kind | summary):\n\
         20261026-100000-2 | title of 20261026-100000-2 | meeting | Retro.\n\
         20261026-100000 | title of 20261026-100000 | meeting | Planning sync.\n",
        "limited"
    );
    assert_eq!(
        library.search("KB_SEARCH", 10).text,
        "1 recordings, newest first (id | started | kind | summary):\n\
         20261026-090000 | title of 20261026-090000 | dictation | Groceries for the week.\n",
        "by transcript"
    );
    assert!(
        library
            .search("planning", 10)
            .text
            .contains("Planning sync."),
        "by summary"
    );
    assert_eq!(kind_name(EntryKind::Dictation), "dictation", "kind");
    assert_eq!(kind_name(EntryKind::Meeting), "meeting", "kind");
}

#[test]
fn get_answers_a_transcript_with_a_meetings_notes() {
    let harness = stocked();
    let library = Library::new(harness.paths.app.clone());
    assert_eq!(
        library.get("20261026-090000"),
        ToolResult::ok(
            "Recording 20261026-090000 (dictation), started title of 20261026-090000\n\
             Summary: Groceries for the week.\n\n\
             ## Transcript\n\nMilk, eggs and a kb_search demo.\n"
        ),
        "dictation"
    );
    assert_eq!(
        library.get("20261026-100000").text,
        "Recording 20261026-100000 (meeting), started title of 20261026-100000\n\
         Summary: Planning sync.\n\n\
         ## Meeting notes\n\n## Summary\nShip on Friday.\n\n\
         ## Transcript\n\nMe: Ship it.\nOthers: Agreed.\n",
        "meeting"
    );
    assert_eq!(
        library.get("20261026-100000-2").text,
        "Recording 20261026-100000-2 (meeting), started title of 20261026-100000-2\n\
         Summary: Retro.\n\n\
         ## Meeting notes\n\n(No notes have been written yet.)\n\n\
         ## Transcript\n\nMe: Went well.\n",
        "meeting without notes"
    );
}

#[test]
fn get_refuses_bad_missing_and_unreadable_entries() {
    let harness = stocked();
    entry(
        &harness.paths.app,
        "20261027-080000",
        "No text.",
        None,
        None,
        None,
    );
    let library = Library::new(harness.paths.app.clone());
    assert_eq!(
        library.get("../secrets"),
        ToolResult::error(
            "\"../secrets\" is not a recording id; ids look like 20261026-140309 (search_recordings lists them)."
        ),
        "bad id"
    );
    assert_eq!(
        library.get("20991231-235959"),
        ToolResult::error("There is no recording 20991231-235959 in the Scriber library."),
        "missing"
    );
    assert_eq!(
        library.get("20261027-080000"),
        ToolResult::error("Recording 20261027-080000 has no readable transcript."),
        "no transcript"
    );
}

#[test]
fn the_library_tools_never_change_the_app_folder() {
    let harness = stocked();
    let before = tree(&harness.paths.app);
    let mut tools = harness.tools();
    let _all = call(
        &mut tools,
        "search_recordings",
        json!({"query": "", "limit": 50}),
    );
    let _some = call(&mut tools, "search_recordings", json!({"query": "ship"}));
    for id in [
        "20261026-090000",
        "20261026-100000",
        "20261026-100000-2",
        "20991231-235959",
        "x",
    ] {
        let _got = call(&mut tools, "get_recording", json!({"id": id}));
    }
    assert_eq!(tree(&harness.paths.app), before, "unchanged");
    assert_eq!(harness.opens(), 0, "no engine");
}

// ---- paths -----------------------------------------------------------------------

#[test]
fn the_folders_are_the_apps_and_the_servers_own() {
    let paths = Paths::under_home(Path::new("/Users/me"));
    assert_eq!(
        paths.app,
        Path::new("/Users/me/Library/Application Support/com.jasonweddington.scriber"),
        "app"
    );
    assert_eq!(
        paths.own,
        Path::new("/Users/me/Library/Application Support/com.jasonweddington.scriber-mcp"),
        "own"
    );
    assert_eq!(
        (APP_ID, MCP_ID),
        (
            "com.jasonweddington.scriber",
            "com.jasonweddington.scriber-mcp"
        ),
        "ids"
    );
    assert_eq!(
        paths.app_model(),
        Path::new(
            "/Users/me/Library/Application Support/com.jasonweddington.scriber/models/ggml-large-v3-turbo.bin"
        ),
        "model"
    );
}

#[test]
fn the_engine_uses_the_apps_model_when_it_is_there() {
    let harness = Harness::new();
    let config = harness.paths.engine_config();
    assert_eq!(
        config.model,
        ModelSource::Local(harness.paths.app_model()),
        "local"
    );
    assert_eq!(config.data_dir, harness.paths.own, "own folder");
    assert!(!config.library && !config.library_summaries, "no library");
    assert!(config.clipboard.is_none(), "no clipboard");
    assert_eq!(config.claude, ClaudeSource::Off, "no claude");
    let without = Harness::without_model();
    assert_eq!(
        without.paths.engine_config().model,
        ModelSource::default(),
        "download"
    );
    std::fs::create_dir_all(without.paths.app_model()).unwrap();
    assert_eq!(
        without.paths.engine_config().model,
        ModelSource::default(),
        "a folder is not a model"
    );
}

// ---- listening ---------------------------------------------------------------------

#[test]
fn listen_stops_at_the_limit_without_speech() {
    let (tx, rx) = mpsc::channel();
    tx.send(SPEECH_LEVEL - 0.01).unwrap();
    tx.send(0.0).unwrap();
    let (stop, took) = timed_listen(rx, Duration::from_millis(50), Duration::from_millis(400));
    assert_eq!(stop, Stop::Limit, "limit");
    assert!(took >= Duration::from_millis(400), "{took:?}");
    drop(tx);
}

#[test]
fn listen_stops_after_silence_following_speech() {
    let (tx, rx) = mpsc::channel();
    tx.send(SPEECH_LEVEL).unwrap();
    let (stop, took) = timed_listen(rx, Duration::from_millis(150), Duration::from_secs(3));
    assert_eq!(stop, Stop::Silence, "silence");
    assert!(took >= Duration::from_millis(150), "{took:?}");
    assert!(took < Duration::from_secs(2), "{took:?}");
    drop(tx);
}

#[test]
fn listen_keeps_going_while_the_user_speaks() {
    let (tx, rx) = mpsc::channel();
    let speaker = thread::spawn(move || {
        for _ in 0..100 {
            if tx.send(0.9).is_err() {
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
    });
    let (stop, took) = timed_listen(rx, Duration::from_millis(200), Duration::from_millis(700));
    assert_eq!(stop, Stop::Limit, "limit");
    assert!(took >= Duration::from_millis(700), "{took:?}");
    speaker.join().unwrap();
}

#[test]
fn listen_stops_when_the_levels_end() {
    let (tx, rx) = mpsc::channel::<f64>();
    drop(tx);
    let (stop, took) = timed_listen(rx, Duration::from_millis(50), Duration::from_secs(4));
    assert_eq!(stop, Stop::Limit, "limit");
    assert!(took < Duration::from_secs(2), "{took:?}");
}

// ---- dictation ---------------------------------------------------------------------

#[test]
fn dictate_records_until_silence_and_answers_the_transcript() {
    let harness = Harness::new();
    let mut dictator = Dictator::new(harness.paths.clone(), harness.opener());
    let voice = Voice::speak(&harness.recorder, 4);
    let start = Instant::now();
    let request = Request {
        terms: vec!["Vortac".to_string()],
        ..quick(150, 8000)
    };
    let result = dictator.dictate(&request);
    drop(voice);
    assert_eq!(result, ToolResult::ok(HEARD), "the transcript");
    assert!(
        start.elapsed() < Duration::from_secs(6),
        "stopped on silence"
    );
    let prompts = locked(&harness.transcriber.prompts).clone();
    assert!(
        prompts.iter().flatten().any(|p| p.contains("Vortac")),
        "terms reach Whisper: {prompts:?}"
    );
    let opened = locked(&harness.opened);
    assert_eq!(opened.len(), 1, "opened once");
    let first = &opened[0];
    assert_eq!(first.data_dir, harness.paths.own, "its own folder");
    assert_eq!(
        first.model,
        ModelSource::Local(harness.paths.app_model()),
        "the app's model"
    );
    assert!(!first.library && !first.library_summaries, "no library");
    assert_eq!(first.claude, ClaudeSource::Off, "no claude");
    drop(opened);
    let loud = Voice::speak(&harness.recorder, u64::MAX);
    let second = dictator.dictate(&quick(50, 300));
    drop(loud);
    assert_eq!(
        second,
        ToolResult::ok(format!("{HEARD}{HIT_LIMIT}")),
        "again, to the limit"
    );
    assert_eq!(harness.opens(), 1, "the engine is kept");
    assert!(
        !harness.paths.app.join("library").exists(),
        "nothing in the app folder"
    );
    dictator.shutdown();
}

#[test]
fn dictate_with_cleanup_feeds_the_context_to_the_cleanup_model() {
    let harness = Harness::new();
    let mut dictator = Dictator::new(harness.paths.clone(), harness.opener());
    let request = Request {
        context: Some("Ship it with kb_search and StreamRecorder today.".to_string()),
        cleanup: true,
        ..quick(50, 300)
    };
    let voice = Voice::speak(&harness.recorder, u64::MAX);
    let result = dictator.dictate(&request);
    let requests = locked(&harness.cleaner.requests).clone();
    assert_eq!(requests.len(), 1, "cleaned once");
    assert!(
        requests[0].contains("kb_search"),
        "context in the glossary: {}",
        requests[0]
    );
    assert!(
        result.text.starts_with(CLEANED),
        "the cleaned text: {}",
        result.text
    );
    assert!(
        harness.engine().settings().cleanup,
        "cleanup on in its own settings"
    );
    let plain = dictator.dictate(&quick(50, 300));
    assert_eq!(plain, ToolResult::ok(format!("{HEARD}{HIT_LIMIT}")), "raw");
    assert_eq!(
        locked(&harness.cleaner.requests).len(),
        1,
        "no cleanup when not asked"
    );
    assert!(!harness.engine().settings().cleanup, "cleanup off again");
    let claude = scriber_engine::Settings {
        cleanup_backend: CleanupBackend::Claude,
        ..harness.engine().settings()
    };
    let _saved = harness.engine().set_settings(claude).unwrap();
    let _local = dictator.dictate(&request);
    assert_eq!(
        harness.engine().settings().cleanup_backend,
        CleanupBackend::Ollama,
        "always the local model"
    );
    drop(voice);
    dictator.shutdown();
}

#[test]
fn dictate_says_when_the_model_is_missing() {
    let mut harness = Harness::new();
    harness.transcriber.model = Some(harness.home.path().join("nowhere.bin"));
    let mut dictator = Dictator::new(harness.paths.clone(), harness.opener());
    assert_eq!(
        dictator.dictate(&quick(50, 300)),
        ToolResult::error(MODEL_MISSING),
        "missing"
    );
    assert!(MODEL_MISSING.contains("scripts/fetch-model.sh"), "says how");
    assert!(
        locked(&harness.transcriber.prompts).is_empty(),
        "nothing recorded"
    );
    dictator.shutdown();
}

#[test]
fn dictate_downloads_the_model_when_the_app_has_none() {
    let mut harness = Harness::without_model();
    harness.transcriber.model = Some(harness.paths.own.join(store::MODEL));
    let mut dictator = Dictator::new(harness.paths.clone(), harness.opener());
    let expected = ToolResult::error(format!("{MODEL_MISSING}{DOWNLOADING}"));
    assert_eq!(dictator.dictate(&quick(50, 300)), expected, "downloading");
    assert_eq!(
        locked(&harness.opened)[0].model,
        ModelSource::default(),
        "the default download"
    );
    let engine = harness.engine();
    let opens = Arc::clone(&harness.downloader.opens);
    eventually("the download to fail", || {
        engine.state().model_error.is_some() && engine.state().download.is_none()
    });
    let tried = opens.load(Ordering::SeqCst);
    assert!(tried >= 1, "it tried");
    assert_eq!(dictator.dictate(&quick(50, 300)), expected, "still missing");
    eventually("a second try", || opens.load(Ordering::SeqCst) > tried);
    dictator.shutdown();
}

#[test]
fn dictate_says_when_its_settings_cannot_be_saved() {
    let harness = Harness::new();
    std::fs::create_dir_all(harness.paths.own.join("settings.json")).unwrap();
    let mut dictator = Dictator::new(harness.paths.clone(), harness.opener());
    let result = dictator.dictate(&quick(50, 300));
    assert!(result.is_error, "an error");
    assert!(
        result
            .text
            .starts_with("Could not set up the dictation: Could not save the settings"),
        "{}",
        result.text
    );
    dictator.shutdown();
}

#[test]
fn dictate_says_when_recording_cannot_start() {
    let mut harness = Harness::new();
    harness.prepare = Some(Arc::new(|engine: &scriber_engine::Engine| {
        let _recording = engine.record().unwrap();
    }));
    let mut dictator = Dictator::new(harness.paths.clone(), harness.opener());
    let result = dictator.dictate(&quick(50, 300));
    assert!(result.is_error, "an error");
    assert!(
        result.text.starts_with("Could not start recording: "),
        "{}",
        result.text
    );
    assert!(result.text.ends_with(MICROPHONE_HINT), "{}", result.text);
    dictator.shutdown();
}

#[test]
fn dictate_reports_a_failed_transcription_then_recovers() {
    let harness = Harness::new();
    harness.transcriber.answer(Err("boom"));
    let mut dictator = Dictator::new(harness.paths.clone(), harness.opener());
    let voice = Voice::speak(&harness.recorder, u64::MAX);
    let failed = dictator.dictate(&quick(50, 300));
    assert!(failed.is_error, "an error");
    assert!(
        failed.text.starts_with("The transcription failed: "),
        "{}",
        failed.text
    );
    let recovered = dictator.dictate(&quick(50, 300));
    assert_eq!(
        recovered,
        ToolResult::ok(format!("{HEARD}{HIT_LIMIT}")),
        "recovered"
    );
    drop(voice);
    dictator.shutdown();
}

#[test]
fn dictate_says_when_nothing_was_heard() {
    let harness = Harness::new();
    harness.transcriber.answer(Ok("  "));
    let mut dictator = Dictator::new(harness.paths.clone(), harness.opener());
    let _voice = Voice::speak(&harness.recorder, u64::MAX);
    assert_eq!(
        dictator.dictate(&quick(50, 300)),
        ToolResult::error(NO_SPEECH),
        "nothing"
    );
    dictator.shutdown();
}

#[test]
fn dictate_ignores_levels_from_before_it_started() {
    let harness = Harness::new();
    let mut dictator = Dictator::new(harness.paths.clone(), harness.opener());
    let _first = dictator.dictate(&quick(50, 200));
    let events = Arc::clone(&locked(&harness.opened)[0].events);
    events(Event::Level(1.0));
    events(Event::OthersLevel(1.0));
    let start = Instant::now();
    let _result = dictator.dictate(&quick(50, 600));
    assert!(
        start.elapsed() >= Duration::from_millis(600),
        "a stale level is not speech"
    );
    dictator.shutdown();
}

#[test]
fn shutdown_is_safe_before_and_after_the_engine_opens() {
    let harness = Harness::new();
    let mut tools = harness.tools();
    tools.shutdown();
    assert_eq!(harness.opens(), 0, "nothing to shut");
    let mut dictator = Dictator::new(harness.paths.clone(), harness.opener());
    let _done = dictator.dictate(&quick(50, 200));
    dictator.shutdown();
    assert_eq!(
        harness.engine().record().unwrap_err(),
        EngineError::ShutDown,
        "shut down"
    );
    dictator.shutdown();
    assert_eq!(harness.opens(), 1, "not reopened");
}
