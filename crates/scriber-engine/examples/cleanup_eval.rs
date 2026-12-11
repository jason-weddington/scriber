//! Cleanup evaluation driver for deterministic offline guard replay and live
//! local/cloud Ollama cleanup evaluations, never run by the gate and never
//! shipped:
//!
//! ```sh
//! cargo run --release -p scriber-engine --example cleanup_eval -- \
//!   --dataset <manifest.json> --mode guards --out <dir> --variant <name>
//!
//! cargo run --release -p scriber-engine --example cleanup_eval -- \
//!   --dataset <manifest.json> --mode live --model <model> --out <dir> --variant <name>
//! ```
//!
//! All pure logic (CLI parsing, dataset validation, Ollama route selection,
//! guard replay, live execution over `Cleaner`, cold/warm latency accounting,
//! and JSON contracts) lives in `scriber_engine::cleanup_eval`
//! (`src/cleanup_eval.rs`), which the gate holds to 100% line coverage and
//! zero surviving mutants. This file only handles process I/O, environment
//! lookups, Git provenance, clock reads, real Ollama adapter execution, and
//! writing `<out>/predictions.jsonl` plus `<out>/manifest.json`.
//!
//! # Exit codes
//!
//! - `0`: run completed with zero adapter errors (guard rejections count as
//!   completed cases); both output files are written.
//! - `1`: CLI, dataset, provenance, or configuration error; neither output
//!   file is created or overwritten.
//! - `2`: run completed with at least one per-case adapter error; both output
//!   files are still written.

use std::fs;
use std::io::Write;
use std::process::{Command, ExitCode};
use std::time::{Duration, Instant};

use scriber_core::cleanup;
use scriber_engine::cleanup_eval::{
    CliAction, CliArgs, EvalClock, LiveConfig, Mode, RunMeta, USAGE, format_manifest_json,
    format_predictions_jsonl, parse_cli, parse_dataset, resolve_host, resolve_ollama_target,
    resolve_provenance, run_guards, run_live, sha256_bytes,
};
use scriber_engine::extract::now_rfc3339;

type Failure = Box<dyn std::error::Error>;

fn main() -> ExitCode {
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    let arg_refs: Vec<&str> = raw_args.iter().map(String::as_str).collect();
    match parse_cli(&arg_refs) {
        Ok(CliAction::Help) => {
            let mut out = std::io::stdout();
            let _unreported = writeln!(out, "{USAGE}");
            ExitCode::from(0)
        }
        Ok(CliAction::Run(cli)) => match run(&cli) {
            Ok(code) => ExitCode::from(code),
            Err(e) => {
                report(&format!("cleanup_eval: {e}"));
                ExitCode::from(1)
            }
        },
        Err(e) => {
            report(&format!("cleanup_eval: {e}"));
            ExitCode::from(1)
        }
    }
}

fn report(line: &str) {
    let mut err = std::io::stderr();
    let _unreported = writeln!(err, "{line}");
}

fn command_stdout(program: &str, args: &[&str]) -> Option<String> {
    let output = Command::new(program).args(args).output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

struct RealClock {
    start: Instant,
}

impl EvalClock for RealClock {
    fn monotonic_now(&mut self) -> Duration {
        self.start.elapsed()
    }

    fn utc_now(&mut self) -> String {
        now_rfc3339()
    }
}

fn run(cli: &CliArgs) -> Result<u8, Failure> {
    let env_commit = std::env::var("SCRIBER_COMMIT").ok();
    let dir = env!("CARGO_MANIFEST_DIR");
    let head = command_stdout("git", &["-C", dir, "rev-parse", "HEAD"]);
    let status = command_stdout("git", &["-C", dir, "status", "--porcelain"]);
    let (scriber_commit, scriber_dirty) =
        resolve_provenance(env_commit.as_deref(), head.as_deref(), status.as_deref())?;

    let dataset_bytes =
        fs::read(&cli.dataset).map_err(|e| format!("{}: {e}", cli.dataset.display()))?;
    let dataset_sha256 = sha256_bytes(&dataset_bytes);
    let dataset_text =
        String::from_utf8(dataset_bytes).map_err(|e| format!("{}: {e}", cli.dataset.display()))?;
    let dataset = parse_dataset(&dataset_text)?;

    let env_host = std::env::var("SCRIBER_HOST").ok();
    let hostname_env = std::env::var("HOSTNAME").ok();
    let system_host =
        command_stdout("hostname", &["-s"]).or_else(|| command_stdout("uname", &["-n"]));
    let host = resolve_host(&[
        env_host.as_deref(),
        hostname_env.as_deref(),
        system_host.as_deref(),
    ]);

    let meta = RunMeta {
        scriber_commit,
        scriber_dirty,
        dataset_sha256,
        variant: cli.variant.clone(),
        host,
    };

    let mut clock = RealClock {
        start: Instant::now(),
    };

    let output = match cli.mode {
        Mode::Guards => run_guards(&dataset, &meta, &mut clock)?,
        Mode::Live => {
            let model = cli
                .model
                .as_deref()
                .ok_or("missing required flag --model for live mode")?;
            let api_key = std::env::var("OLLAMA_API_KEY").ok();
            let target = resolve_ollama_target(
                model,
                cli.ollama_url.as_deref(),
                cli.ollama_cloud_url.as_deref(),
                api_key.as_deref(),
            )?;
            let system_prompt = match &cli.prompt_file {
                Some(path) => {
                    fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?
                }
                None => cleanup::PROMPT.to_string(),
            };
            let live = LiveConfig {
                model: model.to_string(),
                system_prompt,
            };
            let adapter = target.build_adapter();
            run_live(&dataset, &meta, &live, &adapter, &mut clock)?
        }
    };

    let predictions_jsonl = format_predictions_jsonl(&output.predictions)?;
    let manifest_json = format_manifest_json(&output.manifest)?;

    fs::create_dir_all(&cli.out).map_err(|e| format!("{}: {e}", cli.out.display()))?;

    let predictions_path = cli.out.join("predictions.jsonl");
    fs::write(&predictions_path, predictions_jsonl)
        .map_err(|e| format!("{}: {e}", predictions_path.display()))?;

    let manifest_path = cli.out.join("manifest.json");
    fs::write(&manifest_path, manifest_json)
        .map_err(|e| format!("{}: {e}", manifest_path.display()))?;

    Ok(output.manifest.exit_code())
}
