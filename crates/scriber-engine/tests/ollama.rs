//! The Ollama summarizer and cleanup model against a plain HTTP stub on
//! 127.0.0.1.

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc::{self, Receiver};
    use std::thread;
    use std::time::{Duration, Instant};

    use scriber_core::cleanup;
    use scriber_engine::{
        CLEANUP_TIMEOUT, Cleaner as _, KEEP_ALIVE, KEEP_WARM_INTERVAL, NOTES_CONTEXT,
        NOTES_TIMEOUT, OLLAMA_CLOUD_PREFIX, OLLAMA_CLOUD_URL, Ollama, RELEASE_TIMEOUT,
        SUMMARY_TIMEOUT, SYSTEM_PROMPT, Summarizer as _, TAGS_TIMEOUT, WARM_TIMEOUT, Warmer as _,
        installed_models, installed_models_with_auth,
    };
    use serde_json::{Value, json};

    /// A request as the stub read it: its request line and its body.
    type Request = (String, String);

    /// A request as the stub read it, including the raw `Authorization` header
    /// value when present.
    type CapturedRequest = (String, Option<String>, String);

    /// Answers one request with `response` and hands over its request line,
    /// optional `Authorization` header, and body; answers with the base URL.
    fn serve_captured(response: &str) -> (String, Receiver<CapturedRequest>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let response = response.to_string();
        let (tx, rx) = mpsc::channel();
        let _server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream);
            let mut request_line = String::new();
            let _first = reader.read_line(&mut request_line).unwrap();
            let mut length = 0;
            let mut authorization = None;
            loop {
                let mut line = String::new();
                let _header = reader.read_line(&mut line).unwrap();
                if line == "\r\n" || line.is_empty() {
                    break;
                }
                if let Some((name, value)) = line.split_once(':') {
                    let lower = name.trim().to_ascii_lowercase();
                    if lower == "content-length" {
                        length = value.trim().parse().unwrap();
                    } else if lower == "authorization" {
                        let raw = value.trim_end_matches(['\r', '\n']);
                        let raw = raw.strip_prefix(' ').unwrap_or(raw);
                        authorization = Some(raw.to_string());
                    }
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            reader.into_inner().write_all(response.as_bytes()).unwrap();
            tx.send((
                request_line.trim_end().to_string(),
                authorization,
                String::from_utf8(body).unwrap(),
            ))
            .unwrap();
        });
        (base, rx)
    }

    /// Answers one request with `response` and hands the request over;
    /// answers with the base URL.
    fn serve(response: &str) -> (String, Receiver<Request>) {
        let (base, rx) = serve_captured(response);
        let (tx, out) = mpsc::channel();
        let _forward = thread::spawn(move || {
            if let Ok((line, _auth, body)) = rx.recv() {
                let _sent = tx.send((line, body));
            }
        });
        (base, out)
    }

    fn ok(body: &str) -> String {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    const REPLY: &str = r#"{"model":"m","message":{"role":"assistant","content":" A note about the board. "},"done":true}"#;

    #[test]
    fn the_timeout_and_prompt_are_pinned() {
        assert_eq!(SUMMARY_TIMEOUT, Duration::from_secs(60), "timeout");
        assert_eq!(CLEANUP_TIMEOUT, Duration::from_secs(120), "cleanup timeout");
        assert_eq!(
            SYSTEM_PROMPT,
            "You write a one-sentence summary of a dictated note, at most 15 words, plain text, no quotes, no preamble.",
            "prompt"
        );
    }

    fn reply(content: &str) -> String {
        ok(&json!({"message": {"role": "assistant", "content": content}, "done": true, "done_reason": "stop"}).to_string())
    }

    #[test]
    fn a_leaked_closing_think_tag_is_cut_for_cleanup() {
        let (base, _rx) = serve(&reply(
            "Fix the parser.\n</think>\n\n{\"transcript\":\"Fix the parser.\"}",
        ));
        let out = Ollama::with_timeout(&base, "m", CLEANUP_TIMEOUT)
            .clean("", "S", "R")
            .unwrap();
        assert_eq!(out, cleanup::Reply::new("Fix the parser."));
    }

    #[test]
    fn a_leading_think_block_is_dropped() {
        let (base, _rx) = serve(&reply(
            "<think>\nweighing it\n</think>\n\n A note about the board. ",
        ));
        let out = Ollama::new(&base, "m").summarize("", "x").unwrap();
        assert_eq!(out, "A note about the board.");
    }

    #[test]
    fn the_last_closing_tag_wins() {
        let (base, _rx) = serve(&reply("first</think>second</think> third "));
        assert_eq!(Ollama::new(&base, "m").summarize("", "x").unwrap(), "third");
    }

    #[test]
    fn nothing_after_the_tag_is_an_error() {
        let want = "the reply has nothing after </think>";
        let (base1, _rx1) = serve(&reply("Fix the parser.\n</think>\n \n"));
        let e1 = Ollama::new(&base1, "m").summarize("", "x").unwrap_err();
        assert_eq!(e1.0, want);
        let (base2, _rx2) = serve(&reply("Fix the parser.\n</think>\n \n"));
        let e2 = Ollama::with_timeout(&base2, "m", CLEANUP_TIMEOUT)
            .clean("", "S", "R")
            .unwrap_err();
        assert_eq!(e2.0, want);
        let (base3, _rx3) = serve(&reply("</think>"));
        let e3 = Ollama::new(&base3, "m").summarize("", "x").unwrap_err();
        assert_eq!(e3.0, want);
    }

    #[test]
    fn a_half_open_tag_is_unchanged() {
        let (base, _rx) = serve(&reply(" <think> half open "));
        let out = Ollama::new(&base, "m").summarize("", "x").unwrap();
        assert_eq!(out, " <think> half open ");
    }

    #[test]
    fn a_reply_is_its_content_as_is() {
        let (base, rx) = serve(&ok(REPLY));
        let summary = Ollama::new(&base, "qwen3.8:27b-mlx")
            .summarize("", "Check the board.")
            .unwrap();
        assert_eq!(summary, " A note about the board. ", "raw content");
        let (line, body) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(line, "POST /api/chat HTTP/1.1", "the request line");
        let body: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            body,
            json!({
                "model": "qwen3.8:27b-mlx",
                "stream": false,
                "think": false,
                "keep_alive": "10m",
                "messages": [
                    {"role": "system", "content": SYSTEM_PROMPT},
                    {"role": "user", "content": "Check the board."},
                ],
            }),
            "the body"
        );
        assert!(body.get("format").is_none(), "no format on a summary");
    }

    #[test]
    fn a_trailing_slash_posts_to_the_same_path() {
        let (base, rx) = serve(&ok(REPLY));
        let _summary = Ollama::new(&format!("{base}/"), "m")
            .summarize("", "x")
            .unwrap();
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap().0,
            "POST /api/chat HTTP/1.1",
            "one slash"
        );
    }

    #[test]
    fn empty_content_is_returned_for_the_core_to_refuse() {
        let (base, _rx) = serve(&ok(r#"{"message":{"role":"assistant","content":""}}"#));
        assert_eq!(
            Ollama::new(&base, "m").summarize("", "x").unwrap(),
            "",
            "empty"
        );
    }

    #[test]
    fn failures_are_errors() {
        for response in [
            "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                .to_string(),
            ok("not json"),
            ok(r#"{"message":{"role":"assistant"}}"#),
            ok(r#"{"message":{"content":3}}"#),
        ] {
            let (base, _rx) = serve(&response);
            assert!(
                Ollama::new(&base, "m").summarize("", "x").is_err(),
                "{response}"
            );
        }
    }

    #[test]
    fn a_refused_connection_is_an_error() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        assert!(
            Ollama::new(&base, "m").summarize("", "x").is_err(),
            "refused"
        );
    }

    #[test]
    fn a_server_that_never_answers_times_out() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let _server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            thread::sleep(Duration::from_secs(10));
            drop(stream);
        });
        let started = Instant::now();
        let ollama = Ollama::with_timeout(&base, "m", Duration::from_millis(300));
        assert!(ollama.summarize("", "x").is_err(), "timed out");
        assert!(started.elapsed() < Duration::from_secs(5), "promptly");
    }

    #[test]
    fn a_cleanup_sends_its_system_prompt_and_request() {
        let (base, rx) = serve(&reply(r#"{"transcript":" A note about the board. "}"#));
        let reply = Ollama::with_timeout(&base, "m", CLEANUP_TIMEOUT)
            .clean("", "S", "R")
            .unwrap();
        assert_eq!(
            reply,
            cleanup::Reply::new(" A note about the board. "),
            "the field verbatim"
        );
        let (line, body) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(line, "POST /api/chat HTTP/1.1", "the request line");
        let body: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            body,
            json!({
                "model": "m",
                "stream": false,
                "think": false,
                "keep_alive": "10m",
                "format": {
                    "type": "object",
                    "properties": {
                        "replacements": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "from": {"type": "string"},
                                    "to": {"type": "string"},
                                },
                                "required": ["from", "to"],
                            },
                        },
                        "learned": {"type": "array", "items": {"type": "string"}},
                        "transcript": {"type": "string"},
                    },
                    "required": ["replacements", "learned", "transcript"],
                },
                "messages": [
                    {"role": "system", "content": "S"},
                    {"role": "user", "content": "R"},
                ],
            }),
            "the body"
        );
    }

    #[test]
    fn notes_ask_for_a_long_context_and_answer_the_text() {
        assert_eq!(NOTES_TIMEOUT, Duration::from_secs(600), "notes timeout");
        assert_eq!(NOTES_CONTEXT, 32_768, "notes context");
        let (base, rx) = serve(&reply("## Summary\nWe met."));
        let notes = Ollama::with_timeout(&base, "m", CLEANUP_TIMEOUT)
            .notes("", "S", "You: hi")
            .unwrap();
        assert_eq!(notes, "## Summary\nWe met.", "the content as it is");
        let (line, body) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(line, "POST /api/chat HTTP/1.1", "the request line");
        let body: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            body,
            json!({
                "model": "m",
                "stream": false,
                "think": false,
                "keep_alive": "10m",
                "options": {"num_ctx": 32_768},
                "messages": [
                    {"role": "system", "content": "S"},
                    {"role": "user", "content": "You: hi"},
                ],
            }),
            "the body"
        );
    }

    #[test]
    fn notes_wait_longer_than_the_configured_timeout() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let answer = reply("## Summary\nlate");
        let _server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut length = 0;
            loop {
                let mut line = String::new();
                let _read = reader.read_line(&mut line).unwrap();
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
                if line == "\r\n" || line.is_empty() {
                    break;
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            thread::sleep(Duration::from_millis(600));
            stream.write_all(answer.as_bytes()).unwrap();
        });
        let ollama = Ollama::with_timeout(&base, "m", Duration::from_millis(200));
        assert_eq!(
            ollama.notes("", "S", "x").unwrap(),
            "## Summary\nlate",
            "waited"
        );
    }

    #[test]
    fn a_reply_cut_off_at_its_length_is_an_error() {
        let cut = ok(
            r#"{"message":{"role":"assistant","content":"A note"},"done":true,"done_reason":"length"}"#,
        );
        let (summary_base, _summary_rx) = serve(&cut);
        let summary = Ollama::new(&summary_base, "m").summarize("", "x");
        assert!(
            summary.as_ref().is_err_and(|e| e.0.contains("cut off")),
            "summary: {summary:?}"
        );
        let (clean_base, _clean_rx) = serve(&cut);
        let cleaned = Ollama::new(&clean_base, "m").clean("", "S", "R");
        assert!(
            cleaned.as_ref().is_err_and(|e| e.0.contains("cut off")),
            "cleanup: {cleaned:?}"
        );
        let (stop_base, _stop_rx) = serve(&ok(
            r#"{"message":{"role":"assistant","content":"{\"transcript\":\"A note\"}"},"done":true,"done_reason":"stop"}"#,
        ));
        assert_eq!(
            Ollama::new(&stop_base, "m").clean("", "S", "R").unwrap(),
            cleanup::Reply::new("A note"),
            "a finished reply"
        );
    }

    /// The `"model"` the request made by `call` against a stub named.
    fn model_sent(response: &str, call: impl FnOnce(&str)) -> Value {
        let (base, rx) = serve(response);
        call(&base);
        let body: Value =
            serde_json::from_str(&rx.recv_timeout(Duration::from_secs(5)).unwrap().1).unwrap();
        body.get("model").cloned().unwrap()
    }

    #[test]
    fn each_call_asks_its_model_or_the_default() {
        let summary = |chosen: &'static str| {
            model_sent(&ok(REPLY), move |base| {
                let _reply = Ollama::new(base, "d").summarize(chosen, "t").unwrap();
            })
        };
        assert_eq!(summary(""), json!("d"), "summary: the default");
        assert_eq!(summary("m2"), json!("m2"), "summary: chosen");
        let cleanup = |chosen: &'static str| {
            model_sent(&reply(r#"{"transcript":"x"}"#), move |base| {
                let _reply = Ollama::with_timeout(base, "d", CLEANUP_TIMEOUT)
                    .clean(chosen, "S", "R")
                    .unwrap();
            })
        };
        assert_eq!(cleanup(""), json!("d"), "cleanup: the default");
        assert_eq!(cleanup("c2"), json!("c2"), "cleanup: chosen");
    }

    fn cleaned(content: &str) -> Result<cleanup::Reply, String> {
        let (base, _rx) = serve(&reply(content));
        Ollama::with_timeout(&base, "m", CLEANUP_TIMEOUT)
            .clean("", "S", "R")
            .map_err(|e| e.0)
    }

    #[test]
    fn a_cleanup_returns_its_transcript_field() {
        assert_eq!(
            cleaned(r#"{"transcript":" Fix the parser. "}"#),
            Ok(cleanup::Reply::new(" Fix the parser. ")),
            "verbatim"
        );
        assert_eq!(
            cleaned(r#"{"transcript":""}"#),
            Ok(cleanup::Reply::new("")),
            "empty"
        );
        assert_eq!(
            cleaned(r#"{"transcript":"x","note":"y"}"#),
            Ok(cleanup::Reply::new("x")),
            "extra keys"
        );
        assert_eq!(
            cleaned(r#"{"replacements":5,"learned":[1],"transcript":"t"}"#),
            Ok(cleanup::Reply::new("t")),
            "junk arrays"
        );
        assert_eq!(
            cleaned(
                r#"{"replacements":[{"from":"Clawed","to":"Claude"}],"learned":["Claude"],"transcript":"t"}"#
            ),
            Ok(cleanup::Reply {
                replacements: vec![cleanup::Replacement {
                    from: "Clawed".to_string(),
                    to: "Claude".to_string(),
                }],
                learned: vec!["Claude".to_string()],
                transcript: "t".to_string(),
            }),
            "all three fields"
        );
    }

    #[test]
    fn a_cleanup_reply_that_is_not_json_is_an_error() {
        let text = "Fix the parser. I also removed a repeat.";
        assert_eq!(
            cleaned(text),
            Err(format!("the reply is not JSON: {text}")),
            "prose"
        );
        let long = "a".repeat(250);
        assert_eq!(
            cleaned(&long),
            Err(format!("the reply is not JSON: {}…", "a".repeat(200))),
            "250 chars"
        );
        let exact = "a".repeat(200);
        assert_eq!(
            cleaned(&exact),
            Err(format!("the reply is not JSON: {exact}")),
            "200 chars"
        );
        let wide = "é".repeat(201);
        assert_eq!(
            cleaned(&wide),
            Err(format!("the reply is not JSON: {}…", "é".repeat(200))),
            "multibyte"
        );
    }

    #[test]
    fn a_cleanup_reply_without_a_string_transcript_is_an_error() {
        for content in [
            r#"["x"]"#,
            "{}",
            r#"{"text":"x"}"#,
            r#"{"transcript":3}"#,
            r#"{"transcript":null}"#,
        ] {
            assert_eq!(
                cleaned(content),
                Err(format!("the reply has no transcript field: {content}")),
                "{content}"
            );
        }
    }

    #[test]
    fn the_tags_timeout_is_pinned() {
        assert_eq!(TAGS_TIMEOUT, Duration::from_secs(5), "tags timeout");
    }

    /// What `installed_models` answers for a stub replying `response`, and
    /// the request line it sent; `slash` adds a trailing `/` to the URL.
    fn listed(response: &str, slash: bool) -> (Result<Vec<String>, String>, String) {
        let (base, rx) = serve(response);
        let url = if slash { format!("{base}/") } else { base };
        let models = installed_models(&url).map_err(|e| e.0);
        (
            models,
            rx.recv_timeout(Duration::from_secs(5))
                .map(|r| r.0)
                .unwrap_or_default(),
        )
    }

    #[test]
    fn the_installed_models_are_listed_sorted_once_each() {
        let (models, line) = listed(
            &ok(
                r#"{"models":[{"name":"qwen3:8b"},{"name":"gemma3:4b"},{"name":"qwen3:8b"},{"model":"x"},{"name":7}]}"#,
            ),
            false,
        );
        assert_eq!(models.unwrap(), ["gemma3:4b", "qwen3:8b"], "names");
        assert_eq!(line, "GET /api/tags HTTP/1.1", "the request line");
        let (none, _) = listed(&ok(r#"{"models":[]}"#), false);
        assert_eq!(none, Ok(vec![]), "none");
    }

    #[test]
    fn embedding_models_are_not_listed() {
        let (models, _) = listed(
            &ok(
                r#"{"models":[{"name":"qwen3.8:27b-mlx","capabilities":["completion","vision","tools","thinking"]},{"name":"qwen3-embedding:0.6b","capabilities":["tools","thinking","embedding"]},{"name":"nomic:latest","capabilities":["embedding"]},{"name":"empty:1","capabilities":[]},{"name":"odd:1","capabilities":[7,"Completion"]},{"name":"mixed:1","capabilities":[7,"completion"]},{"name":"bge-Embed-chat:1","capabilities":["completion"]}]}"#,
            ),
            false,
        );
        assert_eq!(models.unwrap(), ["mixed:1", "qwen3.8:27b-mlx"], "names");
    }

    #[test]
    fn without_capabilities_only_the_name_hides_a_model() {
        let (models, _) = listed(
            &ok(
                r#"{"models":[{"name":"gemma3:4b"},{"name":"mxbai-EMBED-large:latest"},{"name":"llama3:8b","capabilities":null},{"name":"all-minilm-embedding:1","capabilities":"completion"},{"name":"phi4:14b","capabilities":{"completion":true}}]}"#,
            ),
            false,
        );
        assert_eq!(
            models.unwrap(),
            ["gemma3:4b", "llama3:8b", "phi4:14b"],
            "names"
        );
    }

    #[test]
    fn a_trailing_slash_lists_from_the_same_path() {
        let (_, line) = listed(&ok(r#"{"models":[]}"#), true);
        assert_eq!(line, "GET /api/tags HTTP/1.1", "one slash");
    }

    #[test]
    fn a_listing_that_fails_is_an_error() {
        let (no_list, _) = listed(&ok("{}"), false);
        assert!(
            no_list.as_ref().is_err_and(|e| e.contains("no model list")),
            "no list: {no_list:?}"
        );
        for response in [
            "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                .to_string(),
            ok("not json"),
            ok(r#"{"models":3}"#),
        ] {
            assert!(listed(&response, false).0.is_err(), "{response}");
        }
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        assert!(installed_models(&base).is_err(), "refused");
    }

    #[test]
    fn the_keep_warm_constants_are_pinned() {
        assert_eq!(KEEP_ALIVE, "10m", "keep alive");
        assert_eq!(KEEP_WARM_INTERVAL, Duration::from_secs(240), "interval");
        assert_eq!(WARM_TIMEOUT, Duration::from_secs(60), "warm timeout");
        assert_eq!(RELEASE_TIMEOUT, Duration::from_secs(2), "release timeout");
        assert!(
            KEEP_WARM_INTERVAL < Duration::from_secs(600),
            "renewed within the keep alive"
        );
    }

    const FAILED: &str =
        "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";

    /// The request line and parsed body `call` sent to a stub answering `{}`.
    fn generated(slash: bool, call: impl FnOnce(&Ollama) -> bool) -> (String, Value) {
        let (base, rx) = serve(&ok("{}"));
        let url = if slash { format!("{base}/") } else { base };
        assert!(call(&Ollama::with_timeout(&url, "m", WARM_TIMEOUT)), "ok");
        let (line, body) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        (line, serde_json::from_str(&body).unwrap())
    }

    #[test]
    fn a_warm_loads_the_model_with_the_keep_alive() {
        let (line, body) = generated(false, |o| o.warm("llama3:8b").is_ok());
        assert_eq!(line, "POST /api/generate HTTP/1.1", "the request line");
        assert_eq!(
            body,
            json!({"model": "llama3:8b", "keep_alive": "10m"}),
            "the body"
        );
    }

    #[test]
    fn a_release_unloads_the_model_now() {
        let (line, body) = generated(false, |o| o.release("llama3:8b").is_ok());
        assert_eq!(line, "POST /api/generate HTTP/1.1", "the request line");
        assert_eq!(
            body,
            json!({"model": "llama3:8b", "keep_alive": 0}),
            "the body"
        );
    }

    #[test]
    fn an_unnamed_model_is_the_default_for_warm_and_release() {
        let (_, warm) = generated(false, |o| o.warm("").is_ok());
        assert_eq!(warm, json!({"model": "m", "keep_alive": "10m"}), "warm");
        let (_, release) = generated(false, |o| o.release("").is_ok());
        assert_eq!(release, json!({"model": "m", "keep_alive": 0}), "release");
    }

    #[test]
    fn a_trailing_slash_warms_and_releases_at_the_same_path() {
        let (warm, _) = generated(true, |o| o.warm("m").is_ok());
        assert_eq!(warm, "POST /api/generate HTTP/1.1", "warm");
        let (release, _) = generated(true, |o| o.release("m").is_ok());
        assert_eq!(release, "POST /api/generate HTTP/1.1", "release");
    }

    #[test]
    fn a_failed_status_is_an_error_for_warm_and_release() {
        let (warm_base, _warm_rx) = serve(FAILED);
        assert!(
            Ollama::with_timeout(&warm_base, "m", WARM_TIMEOUT)
                .warm("m")
                .is_err(),
            "warm"
        );
        let (release_base, _release_rx) = serve(FAILED);
        assert!(
            Ollama::with_timeout(&release_base, "m", WARM_TIMEOUT)
                .release("m")
                .is_err(),
            "release"
        );
    }

    #[test]
    fn a_refused_connection_is_an_error_for_warm_and_release() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        let ollama = Ollama::with_timeout(&base, "m", WARM_TIMEOUT);
        assert!(ollama.warm("m").is_err(), "warm");
        assert!(ollama.release("m").is_err(), "release");
    }

    /// A server that accepts one connection and never answers it, for 10 s.
    fn silent_url() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let _server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            thread::sleep(Duration::from_secs(10));
            drop(stream);
        });
        base
    }

    #[test]
    fn a_warm_waits_for_its_own_timeout() {
        let base = silent_url();
        let started = Instant::now();
        let ollama = Ollama::with_timeout(&base, "m", Duration::from_millis(200));
        assert!(ollama.warm("m").is_err(), "timed out");
        assert!(started.elapsed() < Duration::from_secs(1), "promptly");
    }

    #[test]
    fn a_release_waits_at_most_the_release_timeout() {
        let base = silent_url();
        let started = Instant::now();
        let ollama = Ollama::with_timeout(&base, "m", WARM_TIMEOUT);
        assert!(ollama.release("m").is_err(), "timed out");
        let elapsed = started.elapsed();
        assert!(
            elapsed >= Duration::from_millis(1900),
            "the cap: {elapsed:?}"
        );
        assert!(elapsed < Duration::from_secs(5), "not the warm timeout");
    }

    #[test]
    fn cloud_constants_are_pinned() {
        assert_eq!(OLLAMA_CLOUD_URL, "https://ollama.com", "cloud url");
        assert_eq!(OLLAMA_CLOUD_PREFIX, "ollama-cloud:", "cloud prefix");
    }

    #[test]
    fn chat_bearer_auth_and_keep_alive_follow_constructor_and_key_presence() {
        const KEY: &str = " synthetic-chat-key";
        let expected_auth = format!("Bearer {KEY}");

        // Local with_api_key sends Bearer (preserving exact bytes) and retains keep_alive.
        {
            let (base, rx) = serve_captured(&reply(r#"{"transcript":"ok"}"#));
            let out = Ollama::with_api_key(&base, "m", CLEANUP_TIMEOUT, KEY)
                .clean("", "S", "R")
                .unwrap();
            assert_eq!(out, cleanup::Reply::new("ok"), "with_api_key clean");
            let (line, auth, raw_body) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_eq!(line, "POST /api/chat HTTP/1.1", "local auth path");
            assert!(
                auth.as_deref() == Some(expected_auth.as_str()),
                "local with_api_key sends exact bearer header"
            );
            let body: Value = serde_json::from_str(&raw_body).unwrap();
            assert_eq!(
                body.get("keep_alive"),
                Some(&json!(KEEP_ALIVE)),
                "local with_api_key retains keep_alive"
            );
        }

        // Blank or trim-empty key sends no Authorization header on local or cloud.
        for blank in ["", "   \t\r\n "] {
            {
                let (local_base, local_rx) = serve_captured(&reply(r#"{"transcript":"ok"}"#));
                let _local_out = Ollama::with_api_key(&local_base, "m", CLEANUP_TIMEOUT, blank)
                    .clean("", "S", "R")
                    .unwrap();
                let (_line, auth, raw_body) =
                    local_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                assert!(auth.is_none(), "local blank key omits Authorization header");
                let body: Value = serde_json::from_str(&raw_body).unwrap();
                assert_eq!(
                    body.get("keep_alive"),
                    Some(&json!(KEEP_ALIVE)),
                    "local blank key retains keep_alive"
                );
            }
            {
                let (cloud_base, cloud_rx) = serve_captured(&reply(r#"{"transcript":"ok"}"#));
                let _cloud_out =
                    Ollama::cloud_with_url(&cloud_base, "gemma4:31b", CLEANUP_TIMEOUT, blank)
                        .clean("", "S", "R")
                        .unwrap();
                let (_line, auth, raw_body) =
                    cloud_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                assert!(auth.is_none(), "cloud blank key omits Authorization header");
                let body: Value = serde_json::from_str(&raw_body).unwrap();
                assert!(
                    body.get("keep_alive").is_none(),
                    "cloud omits keep_alive even without key"
                );
            }
        }

        // Cloud with nonblank key sends exact Bearer header, omits keep_alive, keeps schema/flags.
        {
            let (cloud_base, cloud_rx) = serve_captured(&reply(r#"{"transcript":"cleaned"}"#));
            let out = Ollama::cloud_with_url(&cloud_base, "gemma4:31b", CLEANUP_TIMEOUT, KEY)
                .clean("gemma4:31b", "SYS", "REQ")
                .unwrap();
            assert_eq!(out, cleanup::Reply::new("cleaned"), "cloud reply");
            let (line, auth, raw_body) = cloud_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_eq!(line, "POST /api/chat HTTP/1.1", "cloud path");
            assert!(
                auth.as_deref() == Some(expected_auth.as_str()),
                "cloud sends exact bearer header"
            );
            let body: Value = serde_json::from_str(&raw_body).unwrap();
            assert!(body.get("keep_alive").is_none(), "cloud omits keep_alive");
            assert_eq!(body.get("model"), Some(&json!("gemma4:31b")), "cloud model");
            assert_eq!(body.get("stream"), Some(&json!(false)), "cloud stream");
            assert_eq!(body.get("think"), Some(&json!(false)), "cloud think");
            assert!(body.get("format").is_some(), "cloud keeps format schema");
            assert_eq!(
                body.get("messages"),
                Some(&json!([
                    {"role": "system", "content": "SYS"},
                    {"role": "user", "content": "REQ"},
                ])),
                "cloud messages"
            );
        }

        // Unauthenticated local new/with_timeout sends no Authorization header.
        {
            let (plain_base, plain_rx) = serve_captured(&ok(REPLY));
            let _summary = Ollama::new(&plain_base, "m").summarize("", "x").unwrap();
            let (_line, auth, _body) = plain_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            assert!(auth.is_none(), "Ollama::new omits Authorization header");
        }
    }

    #[test]
    fn installed_models_with_auth_sends_bearer_only_when_nonblank() {
        const KEY: &str = " synthetic-tags-key";
        let expected_auth = format!("Bearer {KEY}");
        let body = r#"{"models":[{"name":"z:1","capabilities":["completion"]},{"name":"a:1","capabilities":["completion"]},{"name":"a:1"},{"name":"nomic-embed:1"}]}"#;

        {
            let (base, rx) = serve_captured(&ok(body));
            let models = installed_models_with_auth(&format!("{base}/"), Some(KEY)).unwrap();
            assert_eq!(models, ["a:1", "z:1"], "filtered sorted deduped");
            let (line, auth, _) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_eq!(line, "GET /api/tags HTTP/1.1", "tags path");
            assert!(
                auth.as_deref() == Some(expected_auth.as_str()),
                "tags sends exact bearer header"
            );
        }

        for absent in [None, Some(""), Some(" \t\r\n ")] {
            let (base, rx) = serve_captured(&ok(body));
            let models = installed_models_with_auth(&base, absent).unwrap();
            assert_eq!(models, ["a:1", "z:1"], "no-auth tags list");
            let (_line, auth, _) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
            assert!(auth.is_none(), "absent or blank key omits Authorization");
        }
    }

    #[test]
    fn authenticated_chat_and_tags_errors_use_safe_categories_without_echoing_key() {
        const SECRET: &str = "synthetic-echo-secret-999";
        let echoed_401 = format!(
            "HTTP/1.1 401 Unauthorized\r\nX-Echo: {SECRET}\r\nContent-Length: {}\r\nConnection: close\r\n\r\nrejected key {SECRET}",
            format!("rejected key {SECRET}").len()
        );
        let echoed_non_json = ok(&format!("invalid payload echoing {SECRET}"));
        let echoed_not_json_reply = reply(&format!("Sorry, key {SECRET} failed"));
        let echoed_no_transcript = reply(&format!(r#"{{"error":"{SECRET}"}}"#));

        // Authenticated cloud & local chat failures.
        for use_cloud in [true, false] {
            for (label, response, want) in [
                ("status", &echoed_401, "the server answered with HTTP 401"),
                (
                    "invalid json",
                    &echoed_non_json,
                    "the server reply was not valid JSON",
                ),
                (
                    "non-json reply",
                    &echoed_not_json_reply,
                    "the reply is not JSON",
                ),
                (
                    "missing transcript",
                    &echoed_no_transcript,
                    "the reply has no transcript field",
                ),
            ] {
                let (base, _rx) = serve_captured(response);
                let client = if use_cloud {
                    Ollama::cloud_with_url(&base, "m", CLEANUP_TIMEOUT, SECRET)
                } else {
                    Ollama::with_api_key(&base, "m", CLEANUP_TIMEOUT, SECRET)
                };
                let err = client.clean("", "S", "R").unwrap_err().0;
                assert_eq!(err, want, "cloud={use_cloud} {label}");
                assert!(
                    !err.contains(SECRET),
                    "cloud={use_cloud} {label}: hides key"
                );
            }
        }

        // Authenticated transport failure (connection refused).
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let closed = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        let chat_err = Ollama::cloud_with_url(&closed, "m", CLEANUP_TIMEOUT, SECRET)
            .clean("", "S", "R")
            .unwrap_err()
            .0;
        assert_eq!(chat_err, "the request failed", "safe transport error");
        assert!(!chat_err.contains(SECRET), "transport error hides key");

        // Authenticated tags errors.
        let missing_list = ok(&format!(r#"{{"note":"{SECRET}"}}"#));
        for (label, response, want) in [
            (
                "tags status",
                &echoed_401,
                "the server answered with HTTP 401",
            ),
            (
                "tags invalid json",
                &echoed_non_json,
                "the server reply was not valid JSON",
            ),
            ("tags no list", &missing_list, "the reply has no model list"),
        ] {
            let (base, _rx) = serve_captured(response);
            let err = installed_models_with_auth(&base, Some(SECRET))
                .unwrap_err()
                .0;
            assert_eq!(err, want, "{label}");
            assert!(!err.contains(SECRET), "{label}: hides key");
        }

        let tags_err = installed_models_with_auth(&closed, Some(SECRET))
            .unwrap_err()
            .0;
        assert_eq!(tags_err, "the request failed", "safe tags transport error");
        assert!(!tags_err.contains(SECRET), "tags transport hides key");
    }

    #[test]
    fn unauthenticated_chat_and_tags_preserve_raw_transport_and_json_diagnostics() {
        let (chat_status_base, _rx1) = serve_captured(FAILED);
        let chat_status_err = Ollama::new(&chat_status_base, "m")
            .summarize("", "x")
            .unwrap_err()
            .0;
        assert_ne!(
            chat_status_err, "the server answered with HTTP 500",
            "unauthenticated chat status preserves raw ureq diagnostic"
        );
        assert!(
            chat_status_err.contains("500"),
            "unauthenticated chat status mentions status code: {chat_status_err}"
        );

        let (chat_json_base, _rx2) = serve_captured(&ok("not json"));
        let chat_json_err = Ollama::new(&chat_json_base, "m")
            .summarize("", "x")
            .unwrap_err()
            .0;
        assert_ne!(
            chat_json_err, "the server reply was not valid JSON",
            "unauthenticated chat json error preserves raw serde_json diagnostic"
        );
        assert!(
            chat_json_err.contains("line 1"),
            "unauthenticated chat json error carries parser position: {chat_json_err}"
        );

        let (tags_status_base, _rx3) = serve_captured(FAILED);
        let tags_status_err = installed_models(&tags_status_base).unwrap_err().0;
        assert_ne!(
            tags_status_err, "the server answered with HTTP 500",
            "unauthenticated tags status preserves raw ureq diagnostic"
        );
        assert!(
            tags_status_err.contains("500"),
            "unauthenticated tags status mentions status code: {tags_status_err}"
        );

        let (tags_json_base, _rx4) = serve_captured(&ok("not json"));
        let tags_json_err = installed_models(&tags_json_base).unwrap_err().0;
        assert_ne!(
            tags_json_err, "the server reply was not valid JSON",
            "unauthenticated tags json error preserves raw serde_json diagnostic"
        );
        assert!(
            tags_json_err.contains("line 1"),
            "unauthenticated tags json error carries parser position: {tags_json_err}"
        );
    }

    fn cloud_cleaned(content: &str) -> Result<cleanup::Reply, String> {
        let (base, _rx) = serve(&reply(content));
        Ollama::cloud_with_url(&base, "gemma4:31b", CLEANUP_TIMEOUT, "synthetic-cloud-key")
            .clean("", "S", "R")
            .map_err(|e| e.0)
    }

    #[test]
    fn fenced_json_is_accepted_on_cloud_and_rejected_locally() {
        let fenced = "```json\n{\"transcript\":\"Fix the parser.\"}\n```";
        assert_eq!(
            cloud_cleaned(fenced),
            Ok(cleanup::Reply::new("Fix the parser.")),
            "cloud unwraps single json fence"
        );
        assert_eq!(
            cleaned(fenced),
            Err(format!("the reply is not JSON: {fenced}")),
            "unauthenticated local rejects fenced payload with excerpt"
        );
        let (base, _rx) = serve(&reply(fenced));
        let auth_local = Ollama::with_api_key(&base, "m", CLEANUP_TIMEOUT, "synthetic-local-key")
            .clean("", "S", "R")
            .map_err(|e| e.0);
        assert_eq!(
            auth_local,
            Err("the reply is not JSON".to_string()),
            "authenticated local rejects fenced payload with safe error"
        );
    }

    #[test]
    fn cloud_reply_field_accepts_bare_and_strict_single_fence_variants() {
        for (label, payload) in [
            ("bare json", r#"{"transcript":"ok"}"#),
            (
                "bare json outer whitespace",
                "  \r\n{\"transcript\":\"ok\"}\n\t ",
            ),
            ("plain fence lf", "```\n{\"transcript\":\"ok\"}\n```"),
            ("plain fence crlf", "```\r\n{\"transcript\":\"ok\"}\r\n```"),
            ("json fence lf", "```json\n{\"transcript\":\"ok\"}\n```"),
            (
                "JSON fence uppercase",
                "```JSON\n{\"transcript\":\"ok\"}\n```",
            ),
            (
                "Json fence crlf",
                "```Json\r\n{\"transcript\":\"ok\"}\r\n```",
            ),
            (
                "outer whitespace around fence",
                " \n\t```json\n{\"transcript\":\"ok\"}\n```\r\n ",
            ),
            (
                "after think then fence",
                "<think>checking</think>\n\n```json\n{\"transcript\":\"ok\"}\n```",
            ),
        ] {
            assert_eq!(
                cloud_cleaned(payload),
                Ok(cleanup::Reply::new("ok")),
                "{label}"
            );
        }

        let full_fenced = "```json\n{\"replacements\":[{\"from\":\"Clawed\",\"to\":\"Claude\"}],\"learned\":[\"Claude\"],\"transcript\":\"Ask Claude\"}\n```";
        assert_eq!(
            cloud_cleaned(full_fenced),
            Ok(cleanup::Reply {
                replacements: vec![cleanup::Replacement {
                    from: "Clawed".to_string(),
                    to: "Claude".to_string(),
                }],
                learned: vec!["Claude".to_string()],
                transcript: "Ask Claude".to_string(),
            }),
            "cloud fenced reply preserves replacements and learned arrays"
        );
    }

    #[test]
    fn cloud_reply_field_rejects_prose_malformed_fences_and_bad_json() {
        for (label, payload) in [
            (
                "space before json tag",
                "``` json\n{\"transcript\":\"ok\"}\n```",
            ),
            (
                "trailing space on tag",
                "```json \n{\"transcript\":\"ok\"}\n```",
            ),
            (
                "space after opening ticks",
                "``` \n{\"transcript\":\"ok\"}\n```",
            ),
            (
                "four opening backticks",
                "````json\n{\"transcript\":\"ok\"}\n```",
            ),
            ("single line fence", "```json{\"transcript\":\"ok\"}```"),
            (
                "bare cr after open",
                "```json\r{\"transcript\":\"ok\"}\n```",
            ),
            (
                "double cr before lf",
                "```json\r\r\n{\"transcript\":\"ok\"}\n```",
            ),
            ("unknown tag yaml", "```yaml\n{\"transcript\":\"ok\"}\n```"),
            (
                "unknown tag jsonc",
                "```jsonc\n{\"transcript\":\"ok\"}\n```",
            ),
            (
                "closing on same line",
                "```json\n{\"transcript\":\"ok\"}```",
            ),
            (
                "indented closing fence",
                "```json\n{\"transcript\":\"ok\"}\n  ```",
            ),
            (
                "four closing backticks",
                "```json\n{\"transcript\":\"ok\"}\n````",
            ),
            (
                "trailing text on closing line",
                "```json\n{\"transcript\":\"ok\"}\n``` done",
            ),
            (
                "leading cr on closing line",
                "```json\n{\"transcript\":\"ok\"}\n\r```",
            ),
            ("empty fence", "```json\n```"),
            (
                "leading prose",
                "Here is the JSON:\n```json\n{\"transcript\":\"ok\"}\n```",
            ),
            (
                "trailing prose",
                "```json\n{\"transcript\":\"ok\"}\n```\nDone.",
            ),
            (
                "prose after think before fence",
                "<think>ok</think>\nSure:\n```json\n{\"transcript\":\"ok\"}\n```",
            ),
            (
                "multiple fences",
                "```json\n{\"transcript\":\"a\"}\n```\n```json\n{\"transcript\":\"b\"}\n```",
            ),
            (
                "inner triple backticks",
                "```json\n{\"transcript\":\"a ``` b\"}\n```",
            ),
            ("invalid json inside fence", "```json\nnot json\n```"),
        ] {
            assert_eq!(
                cloud_cleaned(payload),
                Err("the reply is not JSON".to_string()),
                "{label}"
            );
        }

        for (label, payload) in [
            ("array in fence", "```json\n[\"x\"]\n```"),
            ("string in fence", "```json\n\"hello\"\n```"),
            ("number in fence", "```json\n42\n```"),
            ("null in fence", "```json\nnull\n```"),
            ("empty object in fence", "```json\n{}\n```"),
            ("wrong key in fence", "```json\n{\"text\":\"x\"}\n```"),
            ("non-string transcript", "```json\n{\"transcript\":3}\n```"),
            ("null transcript", "```json\n{\"transcript\":null}\n```"),
        ] {
            assert_eq!(
                cloud_cleaned(payload),
                Err("the reply has no transcript field".to_string()),
                "{label}"
            );
        }
    }

    /// Binds an ephemeral loopback TCP listener for `https://127.0.0.1:<port>`,
    /// accepts one connection and closes it during the TLS handshake. Exits
    /// after 5 s if no client connects so a failing test never hangs.
    fn aborting_https_peer() -> (String, Receiver<()>, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("https://{}", listener.local_addr().unwrap());
        listener.set_nonblocking(true).unwrap();
        let (tx, rx) = mpsc::channel();
        let handle = thread::spawn(move || {
            let started = Instant::now();
            while started.elapsed() < Duration::from_secs(5) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        drop(stream);
                        let _sent = tx.send(());
                        return;
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => return,
                }
            }
        });
        (base, rx, handle)
    }

    #[test]
    fn cloud_cleaner_returns_safe_error_when_https_peer_aborts_handshake() {
        let (base, accepted, server) = aborting_https_peer();
        let err =
            Ollama::cloud_with_url(&base, "gemma4:31b", Duration::from_secs(5), "dummy-token")
                .clean("", "S", "R")
                .unwrap_err();
        assert_eq!(
            err,
            scriber_engine::PortError("the request failed".to_string()),
            "cloud cleaner maps aborted HTTPS handshake to safe PortError"
        );
        accepted.recv_timeout(Duration::from_secs(5)).unwrap();
        server.join().unwrap();
    }

    #[test]
    fn installed_models_with_auth_returns_safe_error_when_https_peer_aborts_handshake() {
        let (base, accepted, server) = aborting_https_peer();
        let err = installed_models_with_auth(&base, Some("dummy-token")).unwrap_err();
        assert_eq!(
            err,
            scriber_engine::PortError("the request failed".to_string()),
            "authenticated tags listing maps aborted HTTPS handshake to safe PortError"
        );
        accepted.recv_timeout(Duration::from_secs(5)).unwrap();
        server.join().unwrap();
    }

    #[test]
    fn warmer_warm_returns_error_when_https_peer_aborts_handshake() {
        let (base, accepted, server) = aborting_https_peer();
        let result = Ollama::with_timeout(&base, "m", Duration::from_secs(5)).warm("m");
        assert!(
            result.is_err(),
            "Warmer::warm returns Err(PortError) on aborted HTTPS handshake"
        );
        accepted.recv_timeout(Duration::from_secs(5)).unwrap();
        server.join().unwrap();
    }
}
