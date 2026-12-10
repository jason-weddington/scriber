//! Model-agnostic ASR evaluation driver for `datasets/v1.json`-compatible
//! manifests, never run by the gate and never shipped:
//!
//! ```sh
//! cargo run --release -p scriber-engine --example eval -- \
//!   --dataset <manifest.json> --model <path> --out <dir>
//! ```
//!
//! All pure logic (CLI parsing, dataset manifest validation, path containment,
//! SHA-256 checking, decoder planning, capability-budgeted `TranscribeHint`
//! assembly, silence/trim/phantom gating, warmup/cold accounting, and JSON
//! schemas) lives in `scriber_engine::eval` (`src/eval.rs`), which the gate
//! holds to 100% line coverage and zero surviving mutants. This file only
//! handles process I/O, platform audio decoding (`afconvert` on macOS,
//! `ffmpeg` on Linux), constructing `Whisper` (or a future `SpeechRuntime`)
//! and optional `vad_spans`, and writing `<out>/predictions.jsonl` plus
//! `<out>/manifest.json`.
//!
//! # Exit codes
//!
//! - `0`: every selected case succeeded (skipped silent cases count as success).
//! - `1`: CLI, provenance, manifest, model, or warmup error (no outputs written).
//! - `2`: at least one case failed; `<out>/predictions.jsonl` and
//!   `<out>/manifest.json` are still written with per-case errors recorded.

use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, ExitCode};
use std::time::{Duration, Instant};

use scriber_core::ports::Transcriber;
use scriber_engine::eval::{
    CliAction, CliArgs, DecoderPlan, EvalEffects, EvalError, Platform, RunMeta, USAGE,
    decode_f32le_bytes, decode_wav_bytes, default_vad_settings, format_predictions_jsonl,
    parse_cli, parse_dataset, resolve_provenance, run_eval, sha256_file, sha256_reader,
};
use scriber_engine::extract::{VadSettings, file_name, now_rfc3339, read_f32_wav};
use scriber_engine::{Whisper, vad_spans};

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
        Ok(CliAction::Run(cli)) => match run(cli) {
            Ok(code) => ExitCode::from(code),
            Err(e) => {
                report(&format!("eval: {e}"));
                ExitCode::from(1)
            }
        },
        Err(e) => {
            report(&format!("eval: {e}"));
            ExitCode::from(1)
        }
    }
}

fn report(line: &str) {
    let mut err = std::io::stderr();
    let _unreported = writeln!(err, "{line}");
}

#[cfg(target_os = "macos")]
const fn current_platform() -> Platform {
    Platform::MacOs
}

#[cfg(not(target_os = "macos"))]
const fn current_platform() -> Platform {
    Platform::Other
}

fn git(args: &[&str]) -> Option<String> {
    let output = Command::new("git").args(args).output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

struct RealEffects {
    start: Instant,
    silero_model: Option<PathBuf>,
    vad_settings: VadSettings,
}

impl EvalEffects for RealEffects {
    fn decode_audio(&mut self, plan: &DecoderPlan) -> Result<Vec<f32>, EvalError> {
        match plan {
            DecoderPlan::InProcessWav { input } => {
                let bytes = fs::read(input)
                    .map_err(|e| EvalError::Io(format!("{}: {e}", input.display())))?;
                decode_wav_bytes(&bytes)
            }
            DecoderPlan::Afconvert {
                program,
                args,
                temp_wav,
            } => {
                let output = Command::new(program)
                    .args(args)
                    .output()
                    .map_err(|e| EvalError::Audio(format!("{program}: {e}")))?;
                if !output.status.success() {
                    let _removed = fs::remove_file(temp_wav);
                    let stderr = String::from_utf8_lossy(&output.stderr);
                    return Err(EvalError::Audio(format!(
                        "{program} failed ({}): {}",
                        output.status,
                        stderr.trim()
                    )));
                }
                let bytes = fs::read(temp_wav)
                    .map_err(|e| EvalError::Io(format!("{}: {e}", temp_wav.display())));
                let _removed = fs::remove_file(temp_wav);
                read_f32_wav(&bytes?).map_err(|e| EvalError::Audio(e.to_string()))
            }
            DecoderPlan::Ffmpeg { program, args } => {
                let output = Command::new(program)
                    .args(args)
                    .output()
                    .map_err(|e| EvalError::Audio(format!("{program}: {e}")))?;
                if !output.status.success() {
                    let stderr = String::from_utf8_lossy(&output.stderr);
                    return Err(EvalError::Audio(format!(
                        "{program} failed ({}): {}",
                        output.status,
                        stderr.trim()
                    )));
                }
                decode_f32le_bytes(&output.stdout)
            }
        }
    }

    fn run_vad(&mut self, samples: &[f32]) -> Result<Option<Vec<(f64, f64)>>, EvalError> {
        match &self.silero_model {
            Some(model_path) => vad_spans(model_path, samples, &self.vad_settings)
                .map(Some)
                .map_err(|e| EvalError::Runtime(e.to_string())),
            None => Ok(None),
        }
    }

    fn monotonic_now(&mut self) -> Duration {
        self.start.elapsed()
    }

    fn utc_now(&mut self) -> String {
        now_rfc3339()
    }
}

fn run(cli: CliArgs) -> Result<u8, Failure> {
    let env_commit = std::env::var("SCRIBER_COMMIT").ok();
    let dir = env!("CARGO_MANIFEST_DIR");
    let head = git(&["-C", dir, "rev-parse", "HEAD"]);
    let status = git(&["-C", dir, "status", "--porcelain"]);
    let (scriber_commit, scriber_dirty) =
        resolve_provenance(env_commit.as_deref(), head.as_deref(), status.as_deref())?;

    let dataset_bytes =
        fs::read(&cli.dataset).map_err(|e| format!("{}: {e}", cli.dataset.display()))?;
    let dataset_sha256 = sha256_reader(&mut dataset_bytes.as_slice())?;
    let dataset_text =
        String::from_utf8(dataset_bytes).map_err(|e| format!("{}: {e}", cli.dataset.display()))?;
    let dataset = parse_dataset(&dataset_text)?;

    let model_sha256 = sha256_file(&cli.model)?;
    let model_file = file_name(&cli.model.to_string_lossy());

    if let Some(ref silero_path) = cli.silero_model {
        let _opened =
            fs::File::open(silero_path).map_err(|e| format!("{}: {e}", silero_path.display()))?;
    }

    let whisper = match cli.gpu_device {
        Some(device) => Whisper::with_gpu_device(cli.model.clone(), device)?,
        None => Whisper::new(cli.model.clone()),
    };

    fs::create_dir_all(&cli.out).map_err(|e| format!("{}: {e}", cli.out.display()))?;

    let meta = RunMeta {
        scriber_commit,
        scriber_dirty,
        dataset_sha256,
        model_id: cli.model_id,
        model_file,
        model_sha256,
        split: cli.split,
        variant: cli.variant,
        dataset_root: cli.dataset_root,
        temp_dir: cli.out.clone(),
        platform: current_platform(),
        no_warmup: cli.no_warmup,
    };

    let mut effects = RealEffects {
        start: Instant::now(),
        silero_model: cli.silero_model,
        vad_settings: default_vad_settings(),
    };

    let result = run_eval(&dataset, &meta, &whisper, &mut effects);
    let _unloaded = whisper.unload();
    let output = result?;

    let predictions_path = cli.out.join("predictions.jsonl");
    let predictions_jsonl = format_predictions_jsonl(&output.predictions)?;
    fs::write(&predictions_path, predictions_jsonl)
        .map_err(|e| format!("{}: {e}", predictions_path.display()))?;

    let manifest_path = cli.out.join("manifest.json");
    let manifest_json = serde_json::to_vec_pretty(&output.manifest)?;
    fs::write(&manifest_path, manifest_json)
        .map_err(|e| format!("{}: {e}", manifest_path.display()))?;

    Ok(output.manifest.exit_code())
}
