//! Synthetic integration tests for `scriber_engine::cleanup_eval`.
//!
//! Runs completely offline using deterministic fake clocks, recording
//! `Cleaner` fakes, and loopback HTTP stubs for verifying local and cloud
//! `Ollama` adapter routing without a running Ollama service.

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::{BTreeSet, VecDeque};
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::path::PathBuf;
    use std::sync::mpsc::{self, Receiver};
    use std::thread;
    use std::time::Duration;

    use scriber_core::app_terms::AppTerm;
    use scriber_core::cleanup::{self, Replacement, Reply};
    use scriber_core::ports::{Cleaner, PortError};
    use scriber_engine::cleanup_eval::{
        BACKEND_GUARDS, BACKEND_OLLAMA_CLOUD, BACKEND_OLLAMA_LOCAL, CleanupCase, CleanupDataset,
        CleanupEvalError, CliAction, CliArgs, EvalClock, LiveConfig, Mode, OUTCOME_ERROR,
        OllamaTarget, RunMeta, USAGE, format_manifest_json, format_predictions_jsonl,
        format_run_id, parse_cli, parse_dataset, resolve_host, resolve_ollama_target,
        resolve_provenance, run_guards, run_live, sha256_bytes, utc_date_from_rfc3339,
    };
    use scriber_engine::{DEFAULT_OLLAMA_URL, OLLAMA_CLOUD_URL};
    use serde_json::{Value, json};

    // ---- synthetic fakes & helpers -----------------------------------------

    fn dummy_sha(hex_digit: char) -> String {
        std::iter::repeat_n(hex_digit, 64).collect()
    }

    struct FakeClock {
        ticks: VecDeque<Duration>,
        last_tick: Duration,
        utc: String,
    }

    impl FakeClock {
        fn new(utc: &str, millis: &[u64]) -> Self {
            Self {
                ticks: millis.iter().copied().map(Duration::from_millis).collect(),
                last_tick: Duration::ZERO,
                utc: utc.to_string(),
            }
        }
    }

    impl EvalClock for FakeClock {
        fn monotonic_now(&mut self) -> Duration {
            if let Some(tick) = self.ticks.pop_front() {
                self.last_tick = tick;
                tick
            } else {
                self.last_tick = self.last_tick.saturating_add(Duration::from_millis(5));
                self.last_tick
            }
        }

        fn utc_now(&mut self) -> String {
            self.utc.clone()
        }
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct RecordedCall {
        model: String,
        system: String,
        request: String,
    }

    struct FakeCleaner {
        responses: RefCell<VecDeque<Result<Reply, PortError>>>,
        calls: RefCell<Vec<RecordedCall>>,
    }

    impl FakeCleaner {
        fn new(responses: Vec<Result<Reply, PortError>>) -> Self {
            Self {
                responses: RefCell::new(responses.into()),
                calls: RefCell::new(Vec::new()),
            }
        }

        fn calls(&self) -> Vec<RecordedCall> {
            self.calls.borrow().clone()
        }
    }

    impl Cleaner for FakeCleaner {
        fn clean(&self, model: &str, system: &str, request: &str) -> Result<Reply, PortError> {
            self.calls.borrow_mut().push(RecordedCall {
                model: model.to_string(),
                system: system.to_string(),
                request: request.to_string(),
            });
            self.responses
                .borrow_mut()
                .pop_front()
                .unwrap_or_else(|| Err(PortError("unexpected clean call".to_string())))
        }
    }

    fn base_meta() -> RunMeta {
        RunMeta {
            scriber_commit: "0123456789abcdef0123456789abcdef01234567".to_string(),
            scriber_dirty: false,
            dataset_sha256: dummy_sha('a'),
            variant: "baseline".to_string(),
            host: "test-host".to_string(),
        }
    }

    fn make_case(id: &str, split: &str, raw: &str) -> CleanupCase {
        CleanupCase {
            id: id.to_string(),
            split: split.to_string(),
            tags: vec!["general".to_string()],
            raw: raw.to_string(),
            terms: Vec::new(),
            app_terms: Vec::new(),
            replay_reply: None,
        }
    }

    fn assert_cli_rejected(cases: &[(&str, &[&str])]) {
        for (label, args) in cases {
            let err = parse_cli(args).expect_err(label);
            assert!(
                matches!(err, CleanupEvalError::Cli(ref msg) if !msg.is_empty()),
                "{label}: expected non-empty CleanupEvalError::Cli, got {err:?}"
            );
        }
    }

    fn assert_dataset_rejected(cases: &[(&str, String)]) {
        for (label, payload) in cases {
            let err = parse_dataset(payload).expect_err(label);
            assert!(
                matches!(err, CleanupEvalError::Dataset(ref msg) if !msg.is_empty()),
                "{label}: expected non-empty CleanupEvalError::Dataset, got {err:?}"
            );
        }
    }

    type CapturedHttp = (String, Option<String>, String);

    fn serve_ollama_once(response_body: &str) -> (String, Receiver<CapturedHttp>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback listener");
        let base = format!("http://{}", listener.local_addr().expect("local addr"));
        let http = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response_body}",
            response_body.len()
        );
        let (tx, rx) = mpsc::channel();
        let _server = thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept request");
            let mut reader = BufReader::new(stream);
            let mut request_line = String::new();
            let _read = reader.read_line(&mut request_line).expect("request line");
            let mut length = 0usize;
            let mut authorization = None;
            loop {
                let mut line = String::new();
                let _hdr = reader.read_line(&mut line).expect("header line");
                if line == "\r\n" || line.is_empty() {
                    break;
                }
                if let Some((name, value)) = line.split_once(':') {
                    let lower = name.trim().to_ascii_lowercase();
                    if lower == "content-length" {
                        length = value.trim().parse().expect("content length");
                    } else if lower == "authorization" {
                        let raw = value.trim_end_matches(['\r', '\n']);
                        let raw = raw.strip_prefix(' ').unwrap_or(raw);
                        authorization = Some(raw.to_string());
                    }
                }
            }
            let mut body = vec![0u8; length];
            reader.read_exact(&mut body).expect("read body");
            reader
                .into_inner()
                .write_all(http.as_bytes())
                .expect("write response");
            tx.send((
                request_line.trim_end().to_string(),
                authorization,
                String::from_utf8(body).expect("utf8 body"),
            ))
            .expect("send captured request");
        });
        (base, rx)
    }

    // ---- CLI parsing -------------------------------------------------------

    #[test]
    fn cli_parses_help_and_guards_flags() {
        for needle in [
            "--dataset",
            "--mode",
            "--out",
            "--variant",
            "--model",
            "--prompt-file",
            "--ollama-url",
            "--ollama-cloud-url",
            "--no-warmup",
            "--help",
        ] {
            assert!(
                USAGE.contains(needle),
                "USAGE must document {needle}: {USAGE}"
            );
        }

        assert_eq!(parse_cli(&["-h"]), Ok(CliAction::Help), "-h returns Help");
        assert_eq!(
            parse_cli(&["--help"]),
            Ok(CliAction::Help),
            "--help returns Help"
        );
        assert_eq!(Mode::parse("guards"), Some(Mode::Guards), "parse guards");
        assert_eq!(Mode::parse("live"), Some(Mode::Live), "parse live");
        assert_eq!(Mode::parse("Guards"), None, "mode parsing is lowercase");
        assert_eq!(Mode::Guards.as_str(), "guards", "guards as_str");
        assert_eq!(Mode::Live.as_str(), "live", "live as_str");

        let guards = parse_cli(&[
            "--dataset",
            "datasets/cleanup.json",
            "--mode",
            "guards",
            "--out",
            "out/guards",
            "--variant",
            "v1-guards",
        ])
        .expect("guards CLI must parse");
        assert_eq!(
            guards,
            CliAction::Run(CliArgs {
                dataset: PathBuf::from("datasets/cleanup.json"),
                mode: Mode::Guards,
                out: PathBuf::from("out/guards"),
                variant: "v1-guards".to_string(),
                model: None,
                prompt_file: None,
                ollama_url: None,
                ollama_cloud_url: None,
                no_warmup: false,
            }),
            "guards CLI fields must match"
        );
    }

    #[test]
    fn cli_parses_minimal_and_full_live_flags() {
        let live_min = parse_cli(&[
            "--dataset",
            "d.json",
            "--mode",
            "live",
            "--out",
            "out/live",
            "--variant",
            "prompt-a",
            "--model",
            "qwen3.5:9b",
        ])
        .expect("minimal live CLI must parse");
        assert_eq!(
            live_min,
            CliAction::Run(CliArgs {
                dataset: PathBuf::from("d.json"),
                mode: Mode::Live,
                out: PathBuf::from("out/live"),
                variant: "prompt-a".to_string(),
                model: Some("qwen3.5:9b".to_string()),
                prompt_file: None,
                ollama_url: None,
                ollama_cloud_url: None,
                no_warmup: false,
            }),
            "minimal live CLI fields must match"
        );

        let live_full = parse_cli(&[
            "--dataset",
            "d.json",
            "--mode",
            "live",
            "--out",
            "out/live",
            "--variant",
            "prompt-b",
            "--model",
            "ollama-cloud:gemma4:31b",
            "--prompt-file",
            "prompts/custom.txt",
            "--ollama-url",
            "http://127.0.0.1:22434",
            "--ollama-cloud-url",
            "https://cloud.example.test",
            "--no-warmup",
        ])
        .expect("full live CLI must parse");
        assert_eq!(
            live_full,
            CliAction::Run(CliArgs {
                dataset: PathBuf::from("d.json"),
                mode: Mode::Live,
                out: PathBuf::from("out/live"),
                variant: "prompt-b".to_string(),
                model: Some("ollama-cloud:gemma4:31b".to_string()),
                prompt_file: Some(PathBuf::from("prompts/custom.txt")),
                ollama_url: Some("http://127.0.0.1:22434".to_string()),
                ollama_cloud_url: Some("https://cloud.example.test".to_string()),
                no_warmup: true,
            }),
            "full live CLI fields must match"
        );
    }

    #[test]
    fn cli_rejects_missing_required_flags_and_missing_or_blank_values() {
        assert_cli_rejected(&[
            (
                "missing dataset",
                &["--mode", "guards", "--out", "o", "--variant", "v"],
            ),
            (
                "missing mode",
                &["--dataset", "d", "--out", "o", "--variant", "v"],
            ),
            (
                "missing out",
                &["--dataset", "d", "--mode", "guards", "--variant", "v"],
            ),
            (
                "missing variant",
                &["--dataset", "d", "--mode", "guards", "--out", "o"],
            ),
            (
                "missing model in live",
                &[
                    "--dataset",
                    "d",
                    "--mode",
                    "live",
                    "--out",
                    "o",
                    "--variant",
                    "v",
                ],
            ),
            ("missing dataset value", &["--dataset"]),
            ("missing mode value", &["--mode"]),
            ("missing out value", &["--out"]),
            ("missing variant value", &["--variant"]),
            ("missing model value", &["--model"]),
            ("missing prompt-file value", &["--prompt-file"]),
            ("missing ollama-url value", &["--ollama-url"]),
            ("missing ollama-cloud-url value", &["--ollama-cloud-url"]),
            (
                "blank dataset value",
                &[
                    "--dataset",
                    "   ",
                    "--mode",
                    "guards",
                    "--out",
                    "o",
                    "--variant",
                    "v",
                ],
            ),
            (
                "blank variant value",
                &[
                    "--dataset",
                    "d",
                    "--mode",
                    "guards",
                    "--out",
                    "o",
                    "--variant",
                    "\t ",
                ],
            ),
        ]);
    }

    #[test]
    fn cli_rejects_unknown_options_and_bad_mode() {
        let base = |extra: &[&'static str]| {
            let mut args = vec![
                "--dataset",
                "d",
                "--mode",
                "guards",
                "--out",
                "o",
                "--variant",
                "v",
            ];
            args.extend_from_slice(extra);
            args
        };
        assert_cli_rejected(&[
            (
                "unsupported mode",
                &[
                    "--dataset",
                    "d",
                    "--mode",
                    "replay",
                    "--out",
                    "o",
                    "--variant",
                    "v",
                ],
            ),
            ("unknown flag", &base(&["--split", "calibration"])),
            ("stray positional", &base(&["extra"])),
        ]);
    }

    #[test]
    fn cli_rejects_live_only_flags_in_guards_mode() {
        for (label, extra) in [
            ("guards rejects --model", &["--model", "qwen3.5:9b"][..]),
            ("guards rejects --prompt-file", &["--prompt-file", "p.txt"]),
            (
                "guards rejects --ollama-url",
                &["--ollama-url", "http://127.0.0.1:11434"],
            ),
            (
                "guards rejects --ollama-cloud-url",
                &["--ollama-cloud-url", "https://ollama.com"],
            ),
            ("guards rejects --no-warmup", &["--no-warmup"]),
        ] {
            let mut args = vec![
                "--dataset",
                "d",
                "--mode",
                "guards",
                "--out",
                "o",
                "--variant",
                "v",
            ];
            args.extend_from_slice(extra);
            assert_cli_rejected(&[(label, &args)]);
        }
    }

    // ---- dataset parsing & validation --------------------------------------

    #[test]
    fn dataset_parses_valid_manifest_defaults_optionals_and_ignores_extras() {
        let raw = json!({
            "version": "cleanup-v1",
            "created_at": "2026-12-11T00:00:00Z",
            "description": "ignored top-level field",
            "cases": [
                {
                    "id": "c-cal-1",
                    "split": "calibration",
                    "tags": ["glossary", "app-term"],
                    "raw": "Check control plane status.",
                    "terms": ["Vortac"],
                    "app_terms": [{"term": "Vortac", "spoken": "control plane"}],
                    "replay_reply": {
                        "transcript": "Check Vortac status.",
                        "replacements": [{"from": "control plane", "to": "Vortac"}],
                        "learned": []
                    },
                    "expected_outcome": "cleaned",
                    "notes": "ignored case metadata"
                },
                {
                    "id": "c-hold-1",
                    "split": "holdout",
                    "tags": ["minimal"],
                    "raw": "Plain sentence.",
                    "terms": [],
                    "app_terms": null,
                    "replay_reply": null
                },
                {
                    "id": "c-cal-2",
                    "split": "calibration",
                    "tags": [],
                    "raw": "Another sentence.",
                    "terms": ["Scriber"],
                    "replay_reply": {"transcript": "Another sentence."}
                }
            ]
        })
        .to_string();

        let dataset = parse_dataset(&raw).expect("valid cleanup dataset must parse");
        assert_eq!(dataset.version, "cleanup-v1", "version preserved");
        assert_eq!(dataset.cases.len(), 3, "three cases parsed");
        assert_eq!(
            dataset.cases[0].app_terms,
            vec![AppTerm {
                term: "Vortac".to_string(),
                spoken: Some("control plane".to_string()),
            }],
            "app_terms parsed"
        );
        assert_eq!(
            dataset.cases[0].replay_reply,
            Some(Reply {
                replacements: vec![Replacement {
                    from: "control plane".to_string(),
                    to: "Vortac".to_string(),
                }],
                learned: Vec::new(),
                transcript: "Check Vortac status.".to_string(),
            }),
            "structured replay_reply parsed"
        );
        assert!(
            dataset.cases[1].app_terms.is_empty(),
            "explicit null app_terms defaults to empty"
        );
        assert_eq!(
            dataset.cases[1].replay_reply, None,
            "explicit null replay_reply parses as None"
        );
        assert!(
            dataset.cases[2].app_terms.is_empty(),
            "omitted app_terms defaults to empty"
        );
        assert_eq!(
            dataset.cases[2].replay_reply,
            Some(Reply::new("Another sentence.")),
            "minimal replay_reply defaults replacements and learned to empty"
        );
    }

    #[test]
    fn dataset_rejects_bad_schema_duplicate_ids_and_unsupported_splits() {
        assert_dataset_rejected(&[
            ("invalid json", "{not json".to_string()),
            (
                "blank version",
                json!({"version": "  ", "cases": []}).to_string(),
            ),
            (
                "blank case id",
                json!({
                    "version": "v1",
                    "cases": [{"id": " ", "split": "calibration", "tags": [], "raw": "hi", "terms": []}]
                })
                .to_string(),
            ),
            (
                "duplicate case id across splits",
                json!({
                    "version": "v1",
                    "cases": [
                        {"id": "dup-1", "split": "calibration", "tags": [], "raw": "a", "terms": []},
                        {"id": "dup-1", "split": "holdout", "tags": [], "raw": "b", "terms": []}
                    ]
                })
                .to_string(),
            ),
            (
                "unsupported split dev",
                json!({
                    "version": "v1",
                    "cases": [{"id": "c1", "split": "dev", "tags": [], "raw": "a", "terms": []}]
                })
                .to_string(),
            ),
            (
                "case-sensitive split Calibration",
                json!({
                    "version": "v1",
                    "cases": [{"id": "c1", "split": "Calibration", "tags": [], "raw": "a", "terms": []}]
                })
                .to_string(),
            ),
            (
                "missing tags",
                json!({
                    "version": "v1",
                    "cases": [{"id": "c1", "split": "calibration", "raw": "a", "terms": []}]
                })
                .to_string(),
            ),
            (
                "missing terms",
                json!({
                    "version": "v1",
                    "cases": [{"id": "c1", "split": "calibration", "tags": [], "raw": "a"}]
                })
                .to_string(),
            ),
        ]);
    }

    #[test]
    fn dataset_rejects_malformed_replay_replies_and_app_terms() {
        assert_dataset_rejected(&[
            (
                "replay_reply string instead of object",
                json!({
                    "version": "v1",
                    "cases": [{
                        "id": "c1", "split": "calibration", "tags": [], "raw": "a", "terms": [],
                        "replay_reply": "raw string"
                    }]
                })
                .to_string(),
            ),
            (
                "replay_reply missing transcript",
                json!({
                    "version": "v1",
                    "cases": [{
                        "id": "c1", "split": "calibration", "tags": [], "raw": "a", "terms": [],
                        "replay_reply": {"replacements": [], "learned": []}
                    }]
                })
                .to_string(),
            ),
            (
                "replay_reply non-string transcript",
                json!({
                    "version": "v1",
                    "cases": [{
                        "id": "c1", "split": "calibration", "tags": [], "raw": "a", "terms": [],
                        "replay_reply": {"transcript": 42}
                    }]
                })
                .to_string(),
            ),
            (
                "replay_reply malformed replacement missing to",
                json!({
                    "version": "v1",
                    "cases": [{
                        "id": "c1", "split": "calibration", "tags": [], "raw": "a", "terms": [],
                        "replay_reply": {"transcript": "a", "replacements": [{"from": "x"}]}
                    }]
                })
                .to_string(),
            ),
            (
                "replay_reply non-string learned entry",
                json!({
                    "version": "v1",
                    "cases": [{
                        "id": "c1", "split": "calibration", "tags": [], "raw": "a", "terms": [],
                        "replay_reply": {"transcript": "a", "learned": [123]}
                    }]
                })
                .to_string(),
            ),
            (
                "malformed app_terms entry",
                json!({
                    "version": "v1",
                    "cases": [{
                        "id": "c1", "split": "calibration", "tags": [], "raw": "a", "terms": [],
                        "app_terms": [{"spoken": "missing term"}]
                    }]
                })
                .to_string(),
            ),
        ]);
    }

    // ---- guards mode -------------------------------------------------------

    fn guards_fixture_dataset() -> CleanupDataset {
        CleanupDataset {
            version: "cleanup-v1".to_string(),
            cases: vec![
                CleanupCase {
                    id: "g-missing".to_string(),
                    split: "calibration".to_string(),
                    tags: vec!["default-reply".to_string()],
                    raw: "Keep this sentence intact.".to_string(),
                    terms: Vec::new(),
                    app_terms: Vec::new(),
                    replay_reply: None,
                },
                CleanupCase {
                    id: "g-reverted".to_string(),
                    split: "calibration".to_string(),
                    tags: vec!["reverted".to_string()],
                    raw: "Open scryber and meet Sarah today.".to_string(),
                    terms: vec!["Scriber".to_string()],
                    app_terms: Vec::new(),
                    replay_reply: Some(Reply {
                        replacements: vec![
                            Replacement {
                                from: "scryber".to_string(),
                                to: "Scriber".to_string(),
                            },
                            Replacement {
                                from: "Sarah".to_string(),
                                to: "Kubernetes".to_string(),
                            },
                        ],
                        learned: Vec::new(),
                        transcript: "Open Scriber and meet Kubernetes today.".to_string(),
                    }),
                },
                CleanupCase {
                    id: "g-app-learned".to_string(),
                    split: "holdout".to_string(),
                    tags: vec!["app-term".to_string(), "learned".to_string()],
                    raw: "Check control plane with Zeph spelled Z-E-P-H.".to_string(),
                    terms: vec!["Vortac".to_string()],
                    app_terms: vec![AppTerm {
                        term: "Vortac".to_string(),
                        spoken: Some("control plane".to_string()),
                    }],
                    replay_reply: Some(Reply {
                        replacements: vec![
                            Replacement {
                                from: "control plane".to_string(),
                                to: "Vortac".to_string(),
                            },
                            Replacement {
                                from: "Zeph".to_string(),
                                to: "Zeph".to_string(),
                            },
                        ],
                        learned: vec!["Zeph".to_string()],
                        transcript: "Check Vortac with Zeph spelled Z-E-P-H.".to_string(),
                    }),
                },
                CleanupCase {
                    id: "g-rejected".to_string(),
                    split: "holdout".to_string(),
                    tags: vec!["guard-reject".to_string()],
                    raw: "Do not wrap me in a code block.".to_string(),
                    terms: Vec::new(),
                    app_terms: Vec::new(),
                    replay_reply: Some(Reply {
                        replacements: Vec::new(),
                        learned: vec!["Ignored".to_string()],
                        transcript: "```Do not wrap me in a code block.```".to_string(),
                    }),
                },
            ],
        }
    }

    #[test]
    fn run_guards_emits_filtered_reverted_learned_and_rejected_rows() {
        let dataset = guards_fixture_dataset();
        let mut clock = FakeClock::new("2026-12-11T22:15:30Z", &[10, 22, 30, 45, 50, 70, 80, 95]);
        let output =
            run_guards(&dataset, &base_meta(), &mut clock).expect("run_guards must succeed");

        let jsonl = format_predictions_jsonl(&output.predictions).expect("format jsonl");
        let rows: Vec<Value> = jsonl
            .lines()
            .map(|line| serde_json::from_str(line).expect("parse row json"))
            .collect();
        assert_eq!(rows.len(), 4, "four jsonl lines in input order");

        let expected_keys: BTreeSet<&str> = [
            "id",
            "split",
            "tags",
            "outcome",
            "final_transcript",
            "cold",
            "latency_ms",
            "filtered_transcript",
            "reverted_count",
            "learned",
        ]
        .into_iter()
        .collect();
        for (idx, row) in rows.iter().enumerate() {
            let keys: BTreeSet<&str> = row
                .as_object()
                .expect("row object")
                .keys()
                .map(String::as_str)
                .collect();
            assert_eq!(keys, expected_keys, "guards row {idx} exact keys");
            assert_eq!(row["cold"], json!(false), "guards row {idx} cold: false");
        }

        assert_eq!(rows[0]["id"], json!("g-missing"), "row 0 id");
        assert_eq!(rows[0]["outcome"], json!("unchanged"), "row 0 unchanged");
        assert_eq!(
            rows[0]["final_transcript"],
            json!("Keep this sentence intact."),
            "row 0 missing replay_reply defaults to Reply::new(raw)"
        );
        assert_eq!(rows[0]["reverted_count"], json!(0), "row 0 0 reverted");
        assert_eq!(rows[0]["latency_ms"], json!(12.0), "row 0 latency");

        assert_eq!(rows[1]["id"], json!("g-reverted"), "row 1 id");
        assert_eq!(rows[1]["outcome"], json!("cleaned"), "row 1 cleaned");
        assert_eq!(
            rows[1]["filtered_transcript"],
            json!("Open Scriber and meet Sarah today."),
            "row 1 reverts bogus replacement while keeping valid one"
        );
        assert_eq!(rows[1]["reverted_count"], json!(1), "row 1 reverted 1 of 2");
        assert_eq!(rows[1]["latency_ms"], json!(15.0), "row 1 latency");

        assert_eq!(rows[2]["id"], json!("g-app-learned"), "row 2 id");
        assert_eq!(rows[2]["split"], json!("holdout"), "row 2 split");
        assert_eq!(
            rows[2]["final_transcript"],
            json!("Check Vortac with Zeph spelled Z-E-P-H."),
            "row 2 app_terms keeps spoken replacement"
        );
        assert_eq!(rows[2]["reverted_count"], json!(0), "row 2 0 reverted");
        assert_eq!(rows[2]["learned"], json!(["Zeph"]), "row 2 learned Zeph");
        assert_eq!(rows[2]["latency_ms"], json!(20.0), "row 2 latency");

        assert_eq!(rows[3]["id"], json!("g-rejected"), "row 3 id");
        assert_eq!(
            rows[3]["outcome"],
            json!("rejected-fenced"),
            "row 3 rejected-fenced"
        );
        assert_eq!(
            rows[3]["final_transcript"],
            json!("Do not wrap me in a code block."),
            "row 3 falls back to raw on rejection"
        );
        assert_eq!(
            rows[3]["filtered_transcript"],
            json!("```Do not wrap me in a code block.```"),
            "row 3 preserves filtered_transcript"
        );
        assert_eq!(
            rows[3]["learned"],
            json!([]),
            "row 3 learns nothing on rejection"
        );
        assert_eq!(rows[3]["latency_ms"], json!(15.0), "row 3 latency");
    }

    #[test]
    fn run_guards_manifest_pins_exact_schema_and_null_live_fields() {
        let dataset = guards_fixture_dataset();
        let meta = RunMeta {
            scriber_dirty: true,
            ..base_meta()
        };
        let mut clock = FakeClock::new("2026-12-11T22:15:30Z", &[]);
        let output = run_guards(&dataset, &meta, &mut clock).expect("run_guards ok");

        let manifest_text = format_manifest_json(&output.manifest).expect("format manifest");
        assert!(manifest_text.ends_with('\n'), "manifest ends with newline");
        let manifest_val: Value = serde_json::from_str(&manifest_text).expect("parse manifest");
        let actual_keys: BTreeSet<&str> = manifest_val
            .as_object()
            .expect("manifest object")
            .keys()
            .map(String::as_str)
            .collect();
        let expected_keys: BTreeSet<&str> = [
            "run_id",
            "date",
            "dataset_version",
            "dataset_sha256",
            "scriber_commit",
            "scriber_dirty",
            "variant",
            "mode",
            "model",
            "prompt_sha256",
            "host",
            "backend",
            "cases_ok",
            "cases_error",
        ]
        .into_iter()
        .collect();
        assert_eq!(actual_keys, expected_keys, "manifest exact 14 keys");
        assert_eq!(
            manifest_val["run_id"],
            json!("2026-12-11-test-host-guards-baseline"),
            "guards run_id"
        );
        assert_eq!(manifest_val["date"], json!("2026-12-11"), "guards date");
        assert_eq!(
            manifest_val["dataset_version"],
            json!("cleanup-v1"),
            "dataset_version"
        );
        assert_eq!(
            manifest_val["dataset_sha256"],
            json!(dummy_sha('a')),
            "dataset_sha256"
        );
        assert_eq!(
            manifest_val["scriber_commit"],
            json!("0123456789abcdef0123456789abcdef01234567"),
            "scriber_commit"
        );
        assert_eq!(manifest_val["scriber_dirty"], json!(true), "scriber_dirty");
        assert_eq!(manifest_val["variant"], json!("baseline"), "variant");
        assert_eq!(manifest_val["mode"], json!("guards"), "mode");
        assert_eq!(manifest_val["model"], Value::Null, "guards model null");
        assert_eq!(
            manifest_val["prompt_sha256"],
            Value::Null,
            "guards prompt_sha256 null"
        );
        assert_eq!(manifest_val["host"], json!("test-host"), "host");
        assert_eq!(manifest_val["backend"], json!(BACKEND_GUARDS), "backend");
        assert_eq!(manifest_val["cases_ok"], json!(4), "cases_ok");
        assert_eq!(manifest_val["cases_error"], json!(0), "cases_error");
        assert_eq!(output.manifest.exit_code(), 0, "guards exit_code 0");
    }

    // ---- live mode ---------------------------------------------------------

    fn live_fixture_dataset() -> CleanupDataset {
        CleanupDataset {
            version: "cleanup-v1".to_string(),
            cases: vec![
                CleanupCase {
                    id: "live-err-first".to_string(),
                    split: "calibration".to_string(),
                    tags: vec!["timeout".to_string()],
                    raw: "First dictation with vortex.".to_string(),
                    terms: vec!["Vortac".to_string()],
                    app_terms: vec![AppTerm {
                        term: "Vortac".to_string(),
                        spoken: Some("vortex".to_string()),
                    }],
                    replay_reply: None,
                },
                CleanupCase {
                    id: "live-ok-second".to_string(),
                    split: "calibration".to_string(),
                    tags: vec!["glossary".to_string()],
                    raw: "Open scryber and meet Sarah.".to_string(),
                    terms: vec!["Scriber".to_string()],
                    app_terms: Vec::new(),
                    replay_reply: None,
                },
                CleanupCase {
                    id: "live-unchanged".to_string(),
                    split: "holdout".to_string(),
                    tags: vec!["identity".to_string()],
                    raw: "Already clean text.".to_string(),
                    terms: Vec::new(),
                    app_terms: Vec::new(),
                    replay_reply: None,
                },
                CleanupCase {
                    id: "live-rejected".to_string(),
                    split: "holdout".to_string(),
                    tags: vec!["cut-off".to_string()],
                    raw: "Alpha beta gamma delta epsilon.".to_string(),
                    terms: Vec::new(),
                    app_terms: Vec::new(),
                    replay_reply: None,
                },
            ],
        }
    }

    #[test]
    fn run_live_records_requests_and_strips_cloud_prefix() {
        let dataset = live_fixture_dataset();
        let cleaner = FakeCleaner::new(vec![
            Err(PortError("request timed out".to_string())),
            Ok(Reply::new("Open scryber and meet Sarah.")),
            Ok(Reply::new("Already clean text.")),
            Ok(Reply::new("Alpha beta")),
        ]);
        let custom_prompt = "Custom cleanup system prompt.\n";
        let live = LiveConfig {
            model: "ollama-cloud:gemma4:31b".to_string(),
            system_prompt: custom_prompt.to_string(),
        };
        let mut clock = FakeClock::new("2026-12-11T23:00:00Z", &[]);

        let output =
            run_live(&dataset, &base_meta(), &live, &cleaner, &mut clock).expect("run_live ok");
        let calls = cleaner.calls();
        assert_eq!(calls.len(), 4, "one Cleaner::clean call per live case");
        for (idx, (call, case)) in calls.iter().zip(&dataset.cases).enumerate() {
            assert_eq!(
                call.model, "gemma4:31b",
                "call {idx} strips ollama-cloud: prefix"
            );
            assert_eq!(call.system, custom_prompt, "call {idx} system prompt");
            assert_eq!(
                call.request,
                cleanup::request(&case.raw, &case.terms, &case.app_terms),
                "call {idx} submits exact cleanup::request"
            );
        }
        assert!(
            calls[0].request.contains("Vortac (spoken: vortex)"),
            "case 0 request includes app_terms spoken alias"
        );
        assert!(
            calls[2].request.starts_with("Glossary: none\n\n"),
            "case 2 request uses Glossary: none"
        );
        assert_eq!(
            output.manifest.run_id, "2026-12-11-test-host-ollama-cloud-baseline",
            "cloud run_id"
        );
        assert_eq!(output.manifest.mode, Mode::Live, "mode live");
        assert_eq!(
            output.manifest.model.as_deref(),
            Some("ollama-cloud:gemma4:31b"),
            "manifest preserves requested cloud model"
        );
        assert_eq!(
            output.manifest.prompt_sha256.as_deref(),
            Some(sha256_bytes(custom_prompt.as_bytes()).as_str()),
            "prompt_sha256 matches exact custom prompt bytes"
        );
        assert_eq!(
            output.manifest.backend, BACKEND_OLLAMA_CLOUD,
            "cloud backend"
        );
        assert_eq!(output.manifest.cases_ok, 3, "3 ok cases");
        assert_eq!(output.manifest.cases_error, 1, "1 error case");
        assert_eq!(output.manifest.exit_code(), 2, "exit code 2 on error");
    }

    fn assert_live_error_row(row: &Value) {
        let keys: BTreeSet<&str> = row
            .as_object()
            .expect("row 0 object")
            .keys()
            .map(String::as_str)
            .collect();
        let expected: BTreeSet<&str> = [
            "id",
            "split",
            "tags",
            "outcome",
            "final_transcript",
            "cold",
            "latency_ms",
            "error",
        ]
        .into_iter()
        .collect();
        assert_eq!(keys, expected, "live error row omits llm_reply and guards");
        assert_eq!(row["outcome"], json!(OUTCOME_ERROR), "row 0 error");
        assert_eq!(
            row["final_transcript"],
            json!("First dictation with vortex."),
            "row 0 error falls back to raw"
        );
        assert_eq!(row["cold"], json!(true), "first attempt cold on error");
        assert_eq!(row["latency_ms"], json!(1350.0), "row 0 latency");
        assert_eq!(row["error"], json!("request timed out"), "row 0 msg");
    }

    #[test]
    fn run_live_marks_first_error_cold_and_serializes_live_row_contract() {
        let dataset = live_fixture_dataset();
        let raw_reply_second = Reply {
            replacements: vec![
                Replacement {
                    from: "scryber".to_string(),
                    to: "Scriber".to_string(),
                },
                Replacement {
                    from: "Sarah".to_string(),
                    to: "Kubernetes".to_string(),
                },
            ],
            learned: Vec::new(),
            transcript: "Open Scriber and meet Kubernetes.".to_string(),
        };
        let raw_reply_rejected = Reply::new("Alpha beta");
        let cleaner = FakeCleaner::new(vec![
            Err(PortError("request timed out".to_string())),
            Ok(raw_reply_second.clone()),
            Ok(Reply::new("Already clean text.")),
            Ok(raw_reply_rejected.clone()),
        ]);
        let live = LiveConfig {
            model: "ollama-cloud:gemma4:31b".to_string(),
            system_prompt: cleanup::PROMPT.to_string(),
        };
        let mut clock = FakeClock::new(
            "2026-12-11T23:00:00Z",
            &[100, 1450, 1500, 1750, 1800, 1925, 2000, 2110],
        );

        let output =
            run_live(&dataset, &base_meta(), &live, &cleaner, &mut clock).expect("run_live ok");
        let jsonl = format_predictions_jsonl(&output.predictions).expect("format jsonl");
        let rows: Vec<Value> = jsonl
            .lines()
            .map(|line| serde_json::from_str(line).expect("parse jsonl line"))
            .collect();
        assert_eq!(rows.len(), 4, "four live rows");
        assert_live_error_row(&rows[0]);

        let expected_ok_keys: BTreeSet<&str> = [
            "id",
            "split",
            "tags",
            "outcome",
            "final_transcript",
            "cold",
            "latency_ms",
            "llm_reply",
        ]
        .into_iter()
        .collect();
        for (idx, row) in rows.iter().enumerate().skip(1) {
            let keys: BTreeSet<&str> = row
                .as_object()
                .expect("row object")
                .keys()
                .map(String::as_str)
                .collect();
            assert_eq!(keys, expected_ok_keys, "live row {idx} exact keys");
            assert_eq!(row["cold"], json!(false), "row {idx} cold: false");
        }

        assert_eq!(rows[1]["outcome"], json!("cleaned"), "row 1 cleaned");
        assert_eq!(
            rows[1]["final_transcript"],
            json!("Open Scriber and meet Sarah."),
            "row 1 accept_reply reverts bogus replacement"
        );
        assert_eq!(
            rows[1]["llm_reply"],
            serde_json::to_value(&raw_reply_second).expect("reply json"),
            "row 1 preserves original llm_reply"
        );
        assert_eq!(rows[1]["latency_ms"], json!(250.0), "row 1 latency");
        assert_eq!(rows[2]["outcome"], json!("unchanged"), "row 2 unchanged");
        assert_eq!(rows[2]["latency_ms"], json!(125.0), "row 2 latency");
        assert_eq!(
            rows[3]["outcome"],
            json!("rejected-cut-off"),
            "row 3 rejected-cut-off"
        );
        assert_eq!(
            rows[3]["final_transcript"],
            json!("Alpha beta gamma delta epsilon."),
            "row 3 rejected falls back to raw"
        );
        assert_eq!(
            rows[3]["llm_reply"],
            serde_json::to_value(&raw_reply_rejected).expect("rejected reply json"),
            "row 3 preserves rejected llm_reply"
        );
        assert_eq!(rows[3]["latency_ms"], json!(110.0), "row 3 latency");
    }

    #[test]
    fn run_live_local_model_marks_first_success_cold_and_hashes_default_prompt() {
        let dataset = CleanupDataset {
            version: "cleanup-v1".to_string(),
            cases: vec![
                make_case("c1", "calibration", "Hello world."),
                make_case("c2", "holdout", "Second line."),
            ],
        };
        let cleaner = FakeCleaner::new(vec![
            Ok(Reply::new("Hello world.")),
            Ok(Reply::new("Second line.")),
        ]);
        let live = LiveConfig {
            model: "qwen3.5:9b".to_string(),
            system_prompt: cleanup::PROMPT.to_string(),
        };
        let mut clock = FakeClock::new("2026-12-11T10:00:00Z", &[0, 400, 400, 450]);

        let output =
            run_live(&dataset, &base_meta(), &live, &cleaner, &mut clock).expect("run_live ok");
        assert!(output.predictions[0].cold, "first live success is cold");
        assert!(!output.predictions[1].cold, "second live success is warm");
        assert_eq!(
            cleaner.calls()[0].model,
            "qwen3.5:9b",
            "local model passed verbatim"
        );
        assert_eq!(
            output.manifest.backend, BACKEND_OLLAMA_LOCAL,
            "local backend"
        );
        assert_eq!(
            output.manifest.prompt_sha256,
            Some(sha256_bytes(cleanup::PROMPT.as_bytes())),
            "default prompt sha256"
        );
        assert_eq!(output.manifest.cases_ok, 2, "2 ok");
        assert_eq!(output.manifest.cases_error, 0, "0 errors");
        assert_eq!(output.manifest.exit_code(), 0, "exit code 0");
    }

    // ---- Ollama route selection & loopback HTTP stub -----------------------

    #[test]
    fn resolve_ollama_target_routes_local_and_cloud_with_url_overrides() {
        let local_default =
            resolve_ollama_target("qwen3.5:9b", None, None, None).expect("local default route");
        assert_eq!(
            local_default,
            OllamaTarget::Local {
                url: DEFAULT_OLLAMA_URL.to_string(),
                model: "qwen3.5:9b".to_string(),
            },
            "local default target"
        );
        assert_eq!(
            local_default.request_model(),
            "qwen3.5:9b",
            "local request_model"
        );
        assert_eq!(
            local_default.backend(),
            BACKEND_OLLAMA_LOCAL,
            "local backend"
        );
        assert!(
            format!("{local_default:?}").contains("OllamaTarget::Local"),
            "local debug format"
        );

        let local_override = resolve_ollama_target(
            "qwen3.5:9b",
            Some("http://127.0.0.1:22434"),
            Some("https://ignored.example"),
            None,
        )
        .expect("local URL override");
        assert_eq!(
            local_override,
            OllamaTarget::Local {
                url: "http://127.0.0.1:22434".to_string(),
                model: "qwen3.5:9b".to_string(),
            },
            "local URL override"
        );

        let cloud_default =
            resolve_ollama_target("ollama-cloud:gemma4:31b", None, None, Some("secret-token"))
                .expect("cloud default route");
        assert_eq!(
            cloud_default,
            OllamaTarget::Cloud {
                url: OLLAMA_CLOUD_URL.to_string(),
                model: "gemma4:31b".to_string(),
                api_key: "secret-token".to_string(),
            },
            "cloud default strips prefix"
        );
        assert_eq!(
            cloud_default.request_model(),
            "gemma4:31b",
            "cloud request_model"
        );
        assert_eq!(
            cloud_default.backend(),
            BACKEND_OLLAMA_CLOUD,
            "cloud backend"
        );
        let cloud_debug = format!("{cloud_default:?}");
        assert!(
            cloud_debug.contains("[REDACTED]") && !cloud_debug.contains("secret-token"),
            "cloud debug redacts api_key: {cloud_debug}"
        );

        let cloud_override = resolve_ollama_target(
            "ollama-cloud:gemma4:31b",
            Some("http://ignored.local"),
            Some("https://cloud.override.test"),
            Some("secret-token"),
        )
        .expect("cloud URL override");
        assert_eq!(
            cloud_override,
            OllamaTarget::Cloud {
                url: "https://cloud.override.test".to_string(),
                model: "gemma4:31b".to_string(),
                api_key: "secret-token".to_string(),
            },
            "cloud URL override"
        );
    }

    #[test]
    fn resolve_ollama_target_refuses_missing_cloud_key_and_blank_models() {
        for (label, model, key) in [
            ("missing cloud key", "ollama-cloud:gemma4:31b", None),
            ("empty cloud key", "ollama-cloud:gemma4:31b", Some("")),
            (
                "whitespace cloud key",
                "ollama-cloud:gemma4:31b",
                Some("  \t "),
            ),
            ("empty cloud tag", "ollama-cloud:", Some("secret-token")),
            (
                "whitespace cloud tag",
                "ollama-cloud:   ",
                Some("secret-token"),
            ),
            ("blank local model", "   ", None),
        ] {
            let err = resolve_ollama_target(model, None, None, key).expect_err(label);
            assert!(
                matches!(err, CleanupEvalError::Config(ref msg) if !msg.is_empty()),
                "{label}: expected CleanupEvalError::Config, got {err:?}"
            );
        }
    }

    fn loopback_dataset() -> CleanupDataset {
        CleanupDataset {
            version: "v1".to_string(),
            cases: vec![CleanupCase {
                id: "loop-1".to_string(),
                split: "calibration".to_string(),
                tags: vec!["loopback".to_string()],
                raw: "Use scryber daily.".to_string(),
                terms: vec!["Scriber".to_string()],
                app_terms: Vec::new(),
                replay_reply: None,
            }],
        }
    }

    #[test]
    fn built_local_ollama_adapter_routes_over_loopback_http() {
        let local_reply = json!({
            "message": {
                "role": "assistant",
                "content": json!({
                    "replacements": [{"from": "scryber", "to": "Scriber"}],
                    "learned": [],
                    "transcript": "Use Scriber daily."
                }).to_string()
            },
            "done": true,
            "done_reason": "stop"
        })
        .to_string();
        let (local_url, local_rx) = serve_ollama_once(&local_reply);
        let local_target = resolve_ollama_target("qwen3.5:9b", Some(&local_url), None, None)
            .expect("local target");
        assert_eq!(
            local_target,
            OllamaTarget::Local {
                url: local_url.clone(),
                model: "qwen3.5:9b".to_string(),
            },
            "local target must route to loopback stub before sending HTTP"
        );
        let local_adapter = local_target.build_adapter();
        let mut clock = FakeClock::new("2026-12-11T22:00:00Z", &[10, 35]);

        let local_out = run_live(
            &loopback_dataset(),
            &base_meta(),
            &LiveConfig {
                model: "qwen3.5:9b".to_string(),
                system_prompt: cleanup::PROMPT.to_string(),
            },
            &local_adapter,
            &mut clock,
        )
        .expect("local loopback run");
        let (line, auth, body) = local_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("captured local request");
        assert_eq!(line, "POST /api/chat HTTP/1.1", "local path");
        assert_eq!(auth, None, "local request has no Authorization header");
        let payload: Value = serde_json::from_str(&body).expect("local body json");
        assert_eq!(payload["model"], json!("qwen3.5:9b"), "local model payload");
        assert_eq!(
            payload["keep_alive"],
            json!("10m"),
            "local request sends keep_alive"
        );
        assert_eq!(local_out.predictions[0].outcome, "cleaned", "local cleaned");
        assert_eq!(
            local_out.predictions[0].final_transcript, "Use Scriber daily.",
            "local transcript"
        );
    }

    #[test]
    fn built_cloud_ollama_adapter_routes_authenticated_over_loopback_http() {
        let cloud_content = format!(
            "```json\n{}\n```",
            json!({
                "replacements": [{"from": "scryber", "to": "Scriber"}],
                "learned": [],
                "transcript": "Use Scriber daily."
            })
        );
        let cloud_reply = json!({
            "message": {
                "role": "assistant",
                "content": cloud_content
            },
            "done": true,
            "done_reason": "stop"
        })
        .to_string();
        let (cloud_url, cloud_rx) = serve_ollama_once(&cloud_reply);
        let cloud_target = resolve_ollama_target(
            "ollama-cloud:gemma4:31b",
            None,
            Some(&cloud_url),
            Some("synthetic-cloud-token"),
        )
        .expect("cloud target");
        assert_eq!(
            cloud_target,
            OllamaTarget::Cloud {
                url: cloud_url.clone(),
                model: "gemma4:31b".to_string(),
                api_key: "synthetic-cloud-token".to_string(),
            },
            "cloud target must route to loopback stub before sending HTTP"
        );
        let cloud_adapter = cloud_target.build_adapter();
        let mut clock = FakeClock::new("2026-12-11T22:00:00Z", &[10, 60]);

        let cloud_out = run_live(
            &loopback_dataset(),
            &base_meta(),
            &LiveConfig {
                model: "ollama-cloud:gemma4:31b".to_string(),
                system_prompt: cleanup::PROMPT.to_string(),
            },
            &cloud_adapter,
            &mut clock,
        )
        .expect("cloud loopback run");
        let (line, auth, body) = cloud_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("captured cloud request");
        assert_eq!(line, "POST /api/chat HTTP/1.1", "cloud path");
        assert_eq!(
            auth.as_deref(),
            Some("Bearer synthetic-cloud-token"),
            "cloud request sends Bearer Authorization"
        );
        let payload: Value = serde_json::from_str(&body).expect("cloud body json");
        assert_eq!(
            payload["model"],
            json!("gemma4:31b"),
            "cloud request strips ollama-cloud: prefix"
        );
        assert!(
            payload.get("keep_alive").is_none(),
            "cloud request omits keep_alive"
        );
        assert_eq!(cloud_out.predictions[0].outcome, "cleaned", "cloud cleaned");
        assert_eq!(
            cloud_out.predictions[0].final_transcript, "Use Scriber daily.",
            "cloud transcript"
        );
    }

    // ---- helpers, hashing, provenance & metadata validation ----------------

    #[test]
    fn helpers_compute_exact_digests_provenance_host_date_run_id_and_empty_jsonl() {
        assert_eq!(
            sha256_bytes(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            "empty sha256"
        );
        assert_eq!(
            sha256_bytes(b"hello"),
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824",
            "hello sha256"
        );

        assert_eq!(
            resolve_provenance(Some("deadbeef"), Some("ignored"), Some(" M file")),
            Ok(("deadbeef".to_string(), false)),
            "SCRIBER_COMMIT provenance"
        );
        assert_eq!(
            resolve_provenance(None, Some("abc123\n"), Some(" M src/lib.rs\n")),
            Ok(("abc123".to_string(), true)),
            "dirty git provenance"
        );
        assert!(
            matches!(
                resolve_provenance(None, None, None),
                Err(CleanupEvalError::Config(_))
            ),
            "missing commit fails with Config"
        );

        assert_eq!(
            resolve_host(&[None, Some("  "), Some(" studio-mac\n"), Some("other")]),
            "studio-mac",
            "first non-blank trimmed host wins"
        );
        assert_eq!(
            resolve_host(&[None, Some("  ")]),
            "unknown",
            "all-blank host falls back to unknown"
        );

        assert_eq!(
            utc_date_from_rfc3339("2026-12-11T22:05:06Z"),
            Ok("2026-12-11".to_string()),
            "valid RFC 3339 extracts YYYY-MM-DD"
        );
        for (label, bad) in [
            ("too short", "2026-12-1"),
            ("bad year digit", "202a-12-11T00:00:00Z"),
            ("bad first dash", "2026/12-11T00:00:00Z"),
            ("bad second dash", "2026-12/11T00:00:00Z"),
            ("bad day digit", "2026-12-1xT00:00:00Z"),
        ] {
            let err = utc_date_from_rfc3339(bad).expect_err(label);
            assert!(
                matches!(err, CleanupEvalError::Config(_)),
                "{label}: expected Config error, got {err:?}"
            );
        }

        assert_eq!(
            format_run_id("2026-12-11", "studio", "guards", "baseline"),
            "2026-12-11-studio-guards-baseline",
            "canonical run_id format"
        );
        assert_eq!(
            format_predictions_jsonl(&[]).expect("empty jsonl"),
            "",
            "empty predictions serialize to empty string"
        );
    }

    #[test]
    fn runners_reject_blank_metadata_and_invalid_clock() {
        let valid_dataset = CleanupDataset {
            version: "v1".to_string(),
            cases: Vec::new(),
        };
        let cleaner = FakeCleaner::new(Vec::new());
        let valid_live = LiveConfig {
            model: "qwen3.5:9b".to_string(),
            system_prompt: cleanup::PROMPT.to_string(),
        };

        for (label, meta) in [
            (
                "blank commit",
                RunMeta {
                    scriber_commit: " ".to_string(),
                    ..base_meta()
                },
            ),
            (
                "blank dataset_sha256",
                RunMeta {
                    dataset_sha256: String::new(),
                    ..base_meta()
                },
            ),
            (
                "blank variant",
                RunMeta {
                    variant: " \t ".to_string(),
                    ..base_meta()
                },
            ),
            (
                "blank host",
                RunMeta {
                    host: String::new(),
                    ..base_meta()
                },
            ),
        ] {
            let mut clock = FakeClock::new("2026-12-11T00:00:00Z", &[]);
            assert!(
                matches!(
                    run_guards(&valid_dataset, &meta, &mut clock),
                    Err(CleanupEvalError::Config(_))
                ),
                "run_guards rejects {label}"
            );
            assert!(
                matches!(
                    run_live(&valid_dataset, &meta, &valid_live, &cleaner, &mut clock),
                    Err(CleanupEvalError::Config(_))
                ),
                "run_live rejects {label}"
            );
        }

        let blank_version = CleanupDataset {
            version: " ".to_string(),
            cases: Vec::new(),
        };
        let mut clock = FakeClock::new("2026-12-11T00:00:00Z", &[]);
        assert!(
            matches!(
                run_guards(&blank_version, &base_meta(), &mut clock),
                Err(CleanupEvalError::Config(_))
            ),
            "run_guards rejects blank dataset version"
        );

        let mut bad_clock = FakeClock::new("not-a-timestamp", &[]);
        assert!(
            matches!(
                run_guards(&valid_dataset, &base_meta(), &mut bad_clock),
                Err(CleanupEvalError::Config(_))
            ),
            "run_guards rejects malformed UTC timestamp"
        );
        assert!(
            matches!(
                run_live(
                    &valid_dataset,
                    &base_meta(),
                    &valid_live,
                    &cleaner,
                    &mut bad_clock
                ),
                Err(CleanupEvalError::Config(_))
            ),
            "run_live rejects malformed UTC timestamp"
        );
    }

    #[test]
    fn run_live_rejects_blank_prompt_and_blank_models() {
        let dataset = CleanupDataset {
            version: "v1".to_string(),
            cases: Vec::new(),
        };
        let cleaner = FakeCleaner::new(Vec::new());
        let mut clock = FakeClock::new("2026-12-11T00:00:00Z", &[]);
        for (label, live) in [
            (
                "blank system prompt",
                LiveConfig {
                    model: "qwen3.5:9b".to_string(),
                    system_prompt: "  \n ".to_string(),
                },
            ),
            (
                "blank model",
                LiveConfig {
                    model: "  ".to_string(),
                    system_prompt: cleanup::PROMPT.to_string(),
                },
            ),
            (
                "empty cloud model tag",
                LiveConfig {
                    model: "ollama-cloud:  ".to_string(),
                    system_prompt: cleanup::PROMPT.to_string(),
                },
            ),
        ] {
            assert!(
                matches!(
                    run_live(&dataset, &base_meta(), &live, &cleaner, &mut clock),
                    Err(CleanupEvalError::Config(_))
                ),
                "run_live rejects {label}"
            );
        }
    }
}
