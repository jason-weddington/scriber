//! Pure, model-agnostic ASR evaluation driver logic.
//!
//! This module owns CLI parsing, `datasets/v1.json`-compatible manifest
//! parsing, dataset-root path containment, SHA-256 verification, platform
//! audio decoder planning and sample parsing, capability-budgeted
//! [`TranscribeHint`](scriber_core::ports::TranscribeHint) assembly over
//! [`Transcriber`], warmup/cold tracking, and the `predictions.jsonl` /
//! `manifest.json` serialization contracts.
//!
//! Process execution, model construction, and wall-clock/monotonic timing live
//! in `examples/eval.rs`, so every rule here is tested without speech models,
//! external decoder binaries, or private corpora.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use scriber_core::ports::{Transcriber, Transcription};
use scriber_core::speech::SpeechModel;
use scriber_core::transcript::{is_silent, kept_transcription, trim_trailing_silence};
use serde::{Deserialize, Serialize};

use crate::extract::VadSettings;

/// Executable name used for external M4A decoding on non-macOS platforms.
pub const FFMPEG: &str = "ffmpeg";

/// Usage text printed by `examples/eval.rs` for `-h` / `--help`.
pub const USAGE: &str = "\
usage: eval --dataset <manifest.json> --model <path> --out <dir> [options]

Required:
  --dataset <path>          Path to dataset manifest JSON (v1 schema)
  --model <path>            Path to speech model file
  --out <dir>               Output directory for predictions.jsonl and manifest.json

Optional:
  --dataset-root <dir>      Base directory for dataset-relative paths (default: manifest parent or .)
  --split <name>            Filter cases to exact split: calibration | holdout
  --model-id <id>           Speech model catalog id (default: active transcriber model)
  --variant <label>         Free-form variant label recorded in manifest.json
  --gpu-device <index>      Non-negative GPU device index
  --silero-model <path>     Path to Silero VAD model file
  --no-warmup               Skip pre-run model warmup; mark first successful decode as cold
  -h, --help                Show this help text";

/// Why an evaluation step failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EvalError {
    /// Invalid CLI arguments or flags.
    #[error("{0}")]
    Cli(String),
    /// Invalid dataset manifest JSON or schema validation failure.
    #[error("{0}")]
    Manifest(String),
    /// Empty, absolute, traversing, missing, or escaping dataset path.
    #[error("{0}")]
    Path(String),
    /// Invalid SHA-256 format or digest mismatch.
    #[error("{0}")]
    Hash(String),
    /// Unsupported audio format or corrupted audio payload.
    #[error("{0}")]
    Audio(String),
    /// Filesystem, UTF-8, or provenance I/O failure.
    #[error("{0}")]
    Io(String),
    /// Speech transcriber warmup or Silero VAD runtime failure.
    #[error("{0}")]
    Runtime(String),
}

/// Supported dataset splits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Split {
    /// Calibration split used for tuning.
    Calibration,
    /// Holdout split used for final decisions.
    Holdout,
}

impl Split {
    /// Canonical lowercase split name (`"calibration"` or `"holdout"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Calibration => "calibration",
            Self::Holdout => "holdout",
        }
    }

    /// Parses a supported split name (`"calibration"` or `"holdout"`).
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "calibration" => Some(Self::Calibration),
            "holdout" => Some(Self::Holdout),
            _ => None,
        }
    }
}

/// Parsed CLI action for the `eval` driver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliAction {
    /// Print [`USAGE`] and exit 0.
    Help,
    /// Execute an evaluation run with validated arguments.
    Run(CliArgs),
}

/// Validated command-line arguments for the `eval` driver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliArgs {
    /// Path to the dataset manifest JSON file.
    pub dataset: PathBuf,
    /// Base directory for dataset-relative paths.
    pub dataset_root: PathBuf,
    /// Path to the speech model file.
    pub model: PathBuf,
    /// Output directory for `predictions.jsonl` and `manifest.json`.
    pub out: PathBuf,
    /// Optional split filter.
    pub split: Option<Split>,
    /// Optional explicit speech model catalog identifier.
    pub model_id: Option<SpeechModel>,
    /// Optional free-form variant label recorded in `manifest.json`.
    pub variant: Option<String>,
    /// Optional non-negative GPU device index.
    pub gpu_device: Option<i32>,
    /// Optional path to a Silero VAD model file.
    pub silero_model: Option<PathBuf>,
    /// When `true`, skip pre-run warmup and mark the first successful decode as cold.
    pub no_warmup: bool,
}

/// Default dataset root for a manifest path: its parent directory, or `.` when
/// the manifest path has no non-empty parent.
#[must_use]
pub fn default_dataset_root(dataset: &Path) -> PathBuf {
    match dataset.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => PathBuf::from("."),
    }
}

fn next_value<'a>(
    iter: &mut std::slice::Iter<'_, &'a str>,
    flag: &str,
) -> Result<&'a str, EvalError> {
    let value = iter
        .next()
        .copied()
        .ok_or_else(|| EvalError::Cli(format!("missing value for {flag}")))?;
    if value.is_empty() {
        return Err(EvalError::Cli(format!("empty value for {flag}")));
    }
    Ok(value)
}

/// Parses CLI arguments (excluding `argv[0]`) into a [`CliAction`].
///
/// # Errors
///
/// Returns [`EvalError::Cli`] on missing required flags (`--dataset`, `--model`,
/// `--out`), missing or empty flag values, unknown arguments, unsupported
/// `--split` or `--model-id` values, or invalid/negative `--gpu-device` indices.
pub fn parse_cli(args: &[&str]) -> Result<CliAction, EvalError> {
    let mut iter = args.iter();
    let mut dataset: Option<PathBuf> = None;
    let mut dataset_root: Option<PathBuf> = None;
    let mut model: Option<PathBuf> = None;
    let mut out: Option<PathBuf> = None;
    let mut split: Option<Split> = None;
    let mut model_id: Option<SpeechModel> = None;
    let mut variant: Option<String> = None;
    let mut gpu_device: Option<i32> = None;
    let mut silero_model: Option<PathBuf> = None;
    let mut no_warmup = false;

    while let Some(&arg) = iter.next() {
        match arg {
            "-h" | "--help" => return Ok(CliAction::Help),
            "--dataset" => dataset = Some(PathBuf::from(next_value(&mut iter, "--dataset")?)),
            "--dataset-root" => {
                dataset_root = Some(PathBuf::from(next_value(&mut iter, "--dataset-root")?));
            }
            "--model" => model = Some(PathBuf::from(next_value(&mut iter, "--model")?)),
            "--out" => out = Some(PathBuf::from(next_value(&mut iter, "--out")?)),
            "--split" => {
                let raw = next_value(&mut iter, "--split")?;
                split = Some(
                    Split::parse(raw)
                        .ok_or_else(|| EvalError::Cli(format!("unsupported split: {raw}")))?,
                );
            }
            "--model-id" => {
                let raw = next_value(&mut iter, "--model-id")?;
                model_id = Some(
                    SpeechModel::from_id(raw)
                        .ok_or_else(|| EvalError::Cli(format!("unsupported model id: {raw}")))?,
                );
            }
            "--variant" => variant = Some(next_value(&mut iter, "--variant")?.to_string()),
            "--gpu-device" => {
                let raw = next_value(&mut iter, "--gpu-device")?;
                let index = raw
                    .parse::<i32>()
                    .map_err(|_| EvalError::Cli(format!("invalid GPU device index: {raw}")))?;
                if index < 0 {
                    return Err(EvalError::Cli(format!(
                        "GPU device index must be non-negative: {index}"
                    )));
                }
                gpu_device = Some(index);
            }
            "--silero-model" => {
                silero_model = Some(PathBuf::from(next_value(&mut iter, "--silero-model")?));
            }
            "--no-warmup" => no_warmup = true,
            other => return Err(EvalError::Cli(format!("unknown argument: {other}"))),
        }
    }

    let dataset =
        dataset.ok_or_else(|| EvalError::Cli("missing required flag --dataset".into()))?;
    let model = model.ok_or_else(|| EvalError::Cli("missing required flag --model".into()))?;
    let out = out.ok_or_else(|| EvalError::Cli("missing required flag --out".into()))?;
    let dataset_root = dataset_root.unwrap_or_else(|| default_dataset_root(&dataset));

    Ok(CliAction::Run(CliArgs {
        dataset,
        dataset_root,
        model,
        out,
        split,
        model_id,
        variant,
        gpu_device,
        silero_model,
        no_warmup,
    }))
}

/// Top-level `datasets/v1.json`-compatible dataset manifest.
///
/// Extra top-level and per-case keys (such as scorer-only metadata) are ignored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DatasetManifest {
    /// Non-empty schema/dataset version label (for example `"v1"`).
    pub version: String,
    /// Ordered list of dataset cases.
    pub cases: Vec<EvalCase>,
}

/// One dataset case in a [`DatasetManifest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvalCase {
    /// Unique, non-empty case identifier across the entire manifest.
    pub id: String,
    /// Relative path to the case audio file under `dataset_root`.
    pub audio: String,
    /// Dataset split (`"calibration"` or `"holdout"`).
    pub split: String,
    /// Optional 64-character lowercase hex SHA-256 digest of the audio file.
    pub audio_sha256: Option<String>,
    /// Optional explicit audio format (`"wav"` or `"m4a"`).
    pub audio_format: Option<String>,
    /// Optional relative path to a UTF-8 glossary file under `dataset_root`.
    pub vocabulary_file: Option<String>,
    /// Optional relative path to a UTF-8 context file under `dataset_root`.
    pub context_file: Option<String>,
}

/// Parses and validates a `datasets/v1.json`-compatible manifest string.
///
/// Unknown top-level and per-case keys are ignored. Validates that `version` is
/// non-empty, every case has a non-empty unique `id` across the entire
/// manifest, a non-empty `audio` path, and a supported `split`.
///
/// # Errors
///
/// Returns [`EvalError::Manifest`] if JSON parsing or any validation rule fails.
pub fn parse_dataset(json: &str) -> Result<DatasetManifest, EvalError> {
    let manifest: DatasetManifest =
        serde_json::from_str(json).map_err(|e| EvalError::Manifest(e.to_string()))?;
    if manifest.version.trim().is_empty() {
        return Err(EvalError::Manifest(
            "dataset version must be non-empty".to_string(),
        ));
    }
    let mut seen_ids = HashSet::with_capacity(manifest.cases.len());
    for case in &manifest.cases {
        if case.id.trim().is_empty() {
            return Err(EvalError::Manifest("case id must be non-empty".to_string()));
        }
        if !seen_ids.insert(case.id.as_str()) {
            return Err(EvalError::Manifest(format!(
                "duplicate case id: {}",
                case.id
            )));
        }
        if case.audio.trim().is_empty() {
            return Err(EvalError::Manifest(format!(
                "case {}: audio path must be non-empty",
                case.id
            )));
        }
        if Split::parse(&case.split).is_none() {
            return Err(EvalError::Manifest(format!(
                "case {}: unsupported split {}",
                case.id, case.split
            )));
        }
    }
    Ok(manifest)
}

/// Selects cases from `manifest` matching `split` (or all cases when `None`),
/// preserving source order.
#[must_use]
pub fn select_cases(manifest: &DatasetManifest, split: Option<Split>) -> Vec<&EvalCase> {
    manifest
        .cases
        .iter()
        .filter(|case| split.is_none_or(|wanted| case.split == wanted.as_str()))
        .collect()
}

/// Resolves `relative` inside `root`, rejecting empty paths, absolute paths,
/// parent-directory (`..`) traversal components, missing targets, and symlinks
/// whose canonical target escapes the canonicalized `root`.
///
/// # Errors
///
/// Returns [`EvalError::Path`] when any containment check or canonicalization
/// fails.
pub fn resolve_contained_path(root: &Path, relative: &str) -> Result<PathBuf, EvalError> {
    if relative.trim().is_empty() {
        return Err(EvalError::Path(
            "dataset path must be non-empty".to_string(),
        ));
    }
    let rel = Path::new(relative);
    if rel.is_absolute() || rel.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(EvalError::Path(format!(
            "dataset path must be relative without '..': {relative}"
        )));
    }
    let canonical_root = fs::canonicalize(root).map_err(|e| {
        EvalError::Path(format!(
            "cannot canonicalize dataset root {}: {e}",
            root.display()
        ))
    })?;
    let canonical_target = fs::canonicalize(canonical_root.join(rel))
        .map_err(|e| EvalError::Path(format!("cannot resolve dataset path {relative}: {e}")))?;
    if !canonical_target.starts_with(&canonical_root) {
        return Err(EvalError::Path(format!(
            "dataset path escapes root: {relative}"
        )));
    }
    Ok(canonical_target)
}

/// Whether `digest` is a 64-character lowercase hexadecimal SHA-256 string.
#[must_use]
pub fn is_valid_sha256(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Streams `reader` and returns its 64-character lowercase hex SHA-256 digest.
///
/// # Errors
///
/// Returns [`EvalError::Io`] if reading fails.
pub fn sha256_reader(reader: &mut dyn Read) -> Result<String, EvalError> {
    crate::extract::sha256_hex(reader).map_err(|e| EvalError::Io(e.to_string()))
}

/// Computes the 64-character lowercase hex SHA-256 digest of `path`.
///
/// # Errors
///
/// Returns [`EvalError::Io`] if `path` cannot be opened or read.
pub fn sha256_file(path: &Path) -> Result<String, EvalError> {
    let mut file =
        fs::File::open(path).map_err(|e| EvalError::Io(format!("{}: {e}", path.display())))?;
    sha256_reader(&mut file)
}

/// Verifies that `expected` is a valid 64-character lowercase hex SHA-256
/// digest and matches the contents of `path`.
///
/// # Errors
///
/// Returns [`EvalError::Hash`] when `expected` is malformed or mismatches the
/// file's digest, or [`EvalError::Io`] if `path` cannot be read.
pub fn verify_file_sha256(path: &Path, expected: &str) -> Result<(), EvalError> {
    if !is_valid_sha256(expected) {
        return Err(EvalError::Hash(format!(
            "invalid audio_sha256 (expected 64 lowercase hex chars): {expected}"
        )));
    }
    let actual = sha256_file(path)?;
    if actual != expected {
        return Err(EvalError::Hash(format!(
            "audio_sha256 mismatch: expected {expected}, got {actual}"
        )));
    }
    Ok(())
}

/// Supported dataset audio container formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioFormat {
    /// 16 kHz mono WAV (16-bit PCM or 32-bit IEEE float), decoded in-process.
    Wav,
    /// M4A/AAC audio, decoded externally to 16 kHz mono 32-bit float.
    M4a,
}

/// Resolves a case's [`AudioFormat`] from its explicit `audio_format` field or
/// (case-insensitively) from `audio_path`'s file extension.
///
/// # Errors
///
/// Returns [`EvalError::Audio`] when the format is missing or unsupported.
pub fn resolve_audio_format(
    explicit: Option<&str>,
    audio_path: &str,
) -> Result<AudioFormat, EvalError> {
    let label = match explicit {
        Some(fmt) => fmt,
        None => Path::new(audio_path)
            .extension()
            .and_then(OsStr::to_str)
            .ok_or_else(|| {
                EvalError::Audio(format!(
                    "cannot infer audio format from path without extension: {audio_path}"
                ))
            })?,
    };
    match label.to_ascii_lowercase().as_str() {
        "wav" => Ok(AudioFormat::Wav),
        "m4a" => Ok(AudioFormat::M4a),
        _ => Err(EvalError::Audio(format!(
            "unsupported audio format: {label}"
        ))),
    }
}

/// Operating-system family for selecting the external M4A decoder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    /// macOS: decodes M4A with `/usr/bin/afconvert`.
    MacOs,
    /// Non-macOS (for example Linux): decodes M4A with `ffmpeg`.
    Other,
}

/// Concrete plan for decoding one case's audio into 16 kHz mono `f32` samples.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecoderPlan {
    /// Read WAV bytes and decode in-process (16 kHz mono PCM16 or float32).
    InProcessWav {
        /// Canonical path to the WAV file.
        input: PathBuf,
    },
    /// Run `/usr/bin/afconvert` to a temporary float32 WAV, then parse it.
    Afconvert {
        /// Executable path (`/usr/bin/afconvert`).
        program: &'static str,
        /// Command arguments for `afconvert`.
        args: Vec<String>,
        /// Temporary WAV output path to read and remove.
        temp_wav: PathBuf,
    },
    /// Run `ffmpeg` emitting raw 16 kHz mono little-endian `f32` samples to stdout.
    Ffmpeg {
        /// Executable name (`"ffmpeg"`).
        program: &'static str,
        /// Command arguments for `ffmpeg`.
        args: Vec<String>,
    },
}

/// `ffmpeg` arguments that decode `input` to raw 16 kHz mono little-endian
/// 32-bit float PCM on stdout (`pipe:1`).
#[must_use]
pub fn ffmpeg_args(input: &Path) -> Vec<String> {
    vec![
        "-v".to_string(),
        "error".to_string(),
        "-i".to_string(),
        input.to_string_lossy().into_owned(),
        "-f".to_string(),
        "f32le".to_string(),
        "-ac".to_string(),
        "1".to_string(),
        "-ar".to_string(),
        "16000".to_string(),
        "pipe:1".to_string(),
    ]
}

/// Selects the decoder plan for `input` of `format` on `platform`.
///
/// WAV files always decode in-process; M4A files use `/usr/bin/afconvert` on
/// macOS (writing to `temp_wav`) and `ffmpeg` on non-macOS platforms.
#[must_use]
pub fn plan_decoder(
    format: AudioFormat,
    platform: Platform,
    input: &Path,
    temp_wav: &Path,
) -> DecoderPlan {
    match (format, platform) {
        (AudioFormat::Wav, _) => DecoderPlan::InProcessWav {
            input: input.to_path_buf(),
        },
        (AudioFormat::M4a, Platform::MacOs) => DecoderPlan::Afconvert {
            program: crate::AFCONVERT,
            args: crate::extract::afconvert_args(input, temp_wav),
            temp_wav: temp_wav.to_path_buf(),
        },
        (AudioFormat::M4a, Platform::Other) => DecoderPlan::Ffmpeg {
            program: FFMPEG,
            args: ffmpeg_args(input),
        },
    }
}

/// Decodes a 16 kHz mono WAV payload from `bytes`, accepting either 16-bit PCM
/// ([`scriber_core::audio::decode_wav`]) or 32-bit IEEE float
/// ([`crate::extract::read_f32_wav`]).
///
/// # Errors
///
/// Returns [`EvalError::Audio`] if `bytes` is neither a supported 16 kHz mono
/// PCM16 WAV nor a 16 kHz mono float32 WAV.
pub fn decode_wav_bytes(bytes: &[u8]) -> Result<Vec<f32>, EvalError> {
    match scriber_core::audio::decode_wav(bytes) {
        Ok(samples) => Ok(samples),
        Err(pcm_err) => crate::extract::read_f32_wav(bytes).map_err(|f32_err| {
            EvalError::Audio(format!(
                "unsupported WAV (PCM16: {pcm_err}; float32: {f32_err})"
            ))
        }),
    }
}

/// Decodes raw little-endian 32-bit IEEE float PCM bytes (such as `ffmpeg`'s
/// `-f f32le` stdout stream) into `f32` samples.
///
/// # Errors
///
/// Returns [`EvalError::Audio`] when `bytes.len()` is not a multiple of 4.
pub fn decode_f32le_bytes(bytes: &[u8]) -> Result<Vec<f32>, EvalError> {
    let (chunks, remainder) = bytes.as_chunks::<4>();
    if !remainder.is_empty() {
        return Err(EvalError::Audio(format!(
            "raw f32le audio length {} is not a multiple of 4 bytes",
            bytes.len()
        )));
    }
    Ok(chunks
        .iter()
        .map(|chunk| f32::from_le_bytes(*chunk))
        .collect())
}

/// Parses a UTF-8 context file into conversation turns: a valid JSON array of
/// strings yields those turns verbatim; any other content is wrapped as a
/// single turn for [`scriber_core::context::excerpt`].
#[must_use]
pub fn parse_context_turns(contents: &str) -> Vec<String> {
    serde_json::from_str::<Vec<String>>(contents).unwrap_or_else(|_| vec![contents.to_string()])
}

/// Standard Silero VAD settings used by the eval driver when `--silero-model`
/// is supplied.
#[must_use]
pub fn default_vad_settings() -> VadSettings {
    VadSettings {
        name: "default".to_string(),
        threshold: 0.5,
        min_silence_duration_ms: 100,
        speech_pad_ms: 30,
        min_speech_duration_ms: 250,
    }
}

/// Duration of `samples` 16 kHz samples in milliseconds (`samples / 16.0`).
#[must_use]
pub fn samples_to_ms(samples: usize) -> f64 {
    let count = u32::try_from(samples).unwrap_or(u32::MAX);
    f64::from(count) / 16.0
}

/// Converts a [`Duration`] to milliseconds as `f64`.
#[must_use]
pub fn duration_ms_f64(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

/// Resolves `(scriber_commit, scriber_dirty)` from `SCRIBER_COMMIT`,
/// `git rev-parse HEAD`, and `git status --porcelain`.
///
/// When `SCRIBER_COMMIT` is set and non-empty, or `git_status` is unavailable,
/// `scriber_dirty` is `false`.
///
/// # Errors
///
/// Returns [`EvalError::Io`] if neither `env_commit` nor `git_head` supplies a
/// commit identifier.
pub fn resolve_provenance(
    env_commit: Option<&str>,
    git_head: Option<&str>,
    git_status: Option<&str>,
) -> Result<(String, bool), EvalError> {
    let prov = crate::extract::provenance(env_commit, git_head, git_status)
        .map_err(|e| EvalError::Io(e.to_string()))?;
    Ok((prov.scriber_commit, prov.scriber_dirty.unwrap_or(false)))
}

/// One JSONL record written to `<out>/predictions.jsonl`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PredictionRow {
    /// Dataset case identifier (`EvalCase::id`).
    pub case_id: String,
    /// Kept transcription text (`""` on silence, dropped phantom/hallucination, or error).
    pub text: String,
    /// Raw decoded 16 kHz mono duration in milliseconds (`samples / 16.0`), or
    /// `None` if audio decoding failed before samples existed.
    pub audio_ms: Option<f64>,
    /// Trimmed audio duration in milliseconds after `trim_trailing_silence`,
    /// or `None` if skipped as silent or failed before trimming.
    pub trimmed_audio_ms: Option<f64>,
    /// Elapsed milliseconds inside `Transcriber::transcribe`, or `None` if
    /// skipped as silent or errored.
    pub decode_ms: Option<f64>,
    /// Total per-case wall-clock duration in milliseconds.
    pub wall_ms: f64,
    /// `true` only when `--no-warmup` is set and this is the first successful
    /// non-silent transcription; `false` otherwise.
    pub cold: bool,
    /// `None` on success (including silence), or a non-empty error string on
    /// per-case failure.
    pub error: Option<String>,
    /// `true` when `is_silent` short-circuited transcription for this case.
    pub skipped_silent: bool,
    /// `Some(true)` for `Transcription::Timed`, `Some(false)` for
    /// `Transcription::Untimed`, or `None` on silence or error.
    pub timed: Option<bool>,
    /// `Some(phrases.len())` for `Transcription::Timed`, or `None` for
    /// `Transcription::Untimed`, silence, or error.
    pub phrase_count: Option<usize>,
    /// Optional Silero VAD speech spans as `[start_s, end_s]` pairs in seconds;
    /// `None` when Silero VAD is disabled or before audio decode succeeds.
    pub vad_spans: Option<Vec<[f64; 2]>>,
}

/// Run-level summary written to `<out>/manifest.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalManifest {
    /// Scriber git commit SHA (or `SCRIBER_COMMIT`).
    pub scriber_commit: String,
    /// Whether the git working tree had uncommitted changes (`false` when
    /// `SCRIBER_COMMIT` is set or git status is unavailable).
    pub scriber_dirty: bool,
    /// `version` field from the input [`DatasetManifest`].
    pub dataset_version: String,
    /// 64-character lowercase hex SHA-256 of the raw input dataset manifest JSON.
    pub dataset_sha256: String,
    /// Speech model catalog identifier (defaults to the active transcriber's model).
    pub model_id: String,
    /// Basename of the speech model file.
    pub model_file: String,
    /// 64-character lowercase hex SHA-256 of the speech model file.
    pub model_sha256: String,
    /// Optional split filter (`"calibration"` or `"holdout"`).
    pub split: Option<String>,
    /// Optional free-form variant label from `--variant`.
    pub variant: Option<String>,
    /// Elapsed milliseconds spent in `Transcriber::warm`, or `None` when
    /// `--no-warmup` is set.
    pub warmup_ms: Option<f64>,
    /// Total number of emitted prediction rows.
    pub cases_total: usize,
    /// Number of cases that succeeded (including skipped-silent cases).
    pub cases_ok: usize,
    /// Number of cases that failed with a per-case error.
    pub cases_error: usize,
    /// Run start timestamp in ISO-8601 UTC (`RFC 3339`).
    pub started_at: String,
    /// Run finish timestamp in ISO-8601 UTC (`RFC 3339`).
    pub finished_at: String,
}

impl EvalManifest {
    /// Process exit code for the completed run: `0` when every case succeeded,
    /// `2` when at least one case failed.
    #[must_use]
    pub const fn exit_code(&self) -> u8 {
        if self.cases_error > 0 { 2 } else { 0 }
    }
}

/// Static run metadata passed to [`run_eval`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunMeta {
    /// Scriber git commit SHA.
    pub scriber_commit: String,
    /// Whether the git working tree is dirty.
    pub scriber_dirty: bool,
    /// 64-character lowercase hex SHA-256 of the raw dataset manifest JSON.
    pub dataset_sha256: String,
    /// Optional explicit speech model override; defaults to `transcriber.active_model()`.
    pub model_id: Option<SpeechModel>,
    /// Basename of the speech model file.
    pub model_file: String,
    /// 64-character lowercase hex SHA-256 of the speech model file.
    pub model_sha256: String,
    /// Optional split filter.
    pub split: Option<Split>,
    /// Optional free-form variant label.
    pub variant: Option<String>,
    /// Base directory for dataset-relative paths.
    pub dataset_root: PathBuf,
    /// Directory for temporary decoder scratch files (for example macOS `afconvert`).
    pub temp_dir: PathBuf,
    /// Target operating system family for external M4A decoder selection.
    pub platform: Platform,
    /// When `true`, skip pre-run warmup and mark the first successful decode as cold.
    pub no_warmup: bool,
}

/// Caller-supplied runtime effects for [`run_eval`].
pub trait EvalEffects {
    /// Decodes audio according to `plan` into 16 kHz mono `f32` samples.
    ///
    /// # Errors
    ///
    /// Returns [`EvalError`] if reading or decoding fails.
    fn decode_audio(&mut self, plan: &DecoderPlan) -> Result<Vec<f32>, EvalError>;

    /// Optionally runs Silero VAD on decoded 16 kHz mono `samples`, returning
    /// `Ok(None)` when Silero VAD is disabled, or `Ok(Some(spans))` as
    /// `(start_s, end_s)` pairs in seconds.
    ///
    /// # Errors
    ///
    /// Returns [`EvalError`] if Silero VAD is enabled and fails.
    fn run_vad(&mut self, samples: &[f32]) -> Result<Option<Vec<(f64, f64)>>, EvalError>;

    /// Monotonic elapsed time since an arbitrary epoch, for timing warmup,
    /// decode, and per-case wall-clock durations.
    fn monotonic_now(&mut self) -> Duration;

    /// Current UTC wall-clock timestamp formatted as ISO-8601 (`RFC 3339`).
    fn utc_now(&mut self) -> String;
}

/// Complete output of an evaluation run.
#[derive(Debug, Clone, PartialEq)]
pub struct EvalOutput {
    /// Per-case prediction rows in dataset source order.
    pub predictions: Vec<PredictionRow>,
    /// Run-level manifest whose totals match `predictions`.
    pub manifest: EvalManifest,
}

/// Runs the model-agnostic evaluation pipeline over `dataset` using
/// `transcriber` and caller-supplied `effects`.
///
/// When `meta.no_warmup` is `false`, calls `transcriber.warm()` once before any
/// case runs and fails closed if warmup fails. Per-case failures (path
/// containment, hash mismatch, decoder, VAD, or transcriber errors) are
/// recorded on that case's [`PredictionRow`] so remaining cases continue.
///
/// # Errors
///
/// Returns [`EvalError::Runtime`] if pre-run warmup fails.
pub fn run_eval(
    dataset: &DatasetManifest,
    meta: &RunMeta,
    transcriber: &dyn Transcriber,
    effects: &mut dyn EvalEffects,
) -> Result<EvalOutput, EvalError> {
    let started_at = effects.utc_now();
    let effective_model = meta.model_id.unwrap_or_else(|| transcriber.active_model());
    let budgets = effective_model.spec().hint_budgets();

    let warmup_ms = if meta.no_warmup {
        None
    } else {
        let t0 = effects.monotonic_now();
        transcriber
            .warm()
            .map_err(|e| EvalError::Runtime(format!("warmup failed: {e}")))?;
        let t1 = effects.monotonic_now();
        Some(duration_ms_f64(t1.saturating_sub(t0)))
    };

    let mut cold_armed = meta.no_warmup;
    let selected = select_cases(dataset, meta.split);
    let mut predictions = Vec::with_capacity(selected.len());
    for (index, case) in selected.into_iter().enumerate() {
        let row = run_case(
            index,
            case,
            meta,
            budgets,
            transcriber,
            effects,
            &mut cold_armed,
        );
        predictions.push(row);
    }

    let cases_total = predictions.len();
    let cases_error = predictions.iter().filter(|row| row.error.is_some()).count();
    let cases_ok = cases_total.saturating_sub(cases_error);
    let finished_at = effects.utc_now();

    let manifest = EvalManifest {
        scriber_commit: meta.scriber_commit.clone(),
        scriber_dirty: meta.scriber_dirty,
        dataset_version: dataset.version.clone(),
        dataset_sha256: meta.dataset_sha256.clone(),
        model_id: effective_model.id().to_string(),
        model_file: meta.model_file.clone(),
        model_sha256: meta.model_sha256.clone(),
        split: meta.split.map(|s| s.as_str().to_string()),
        variant: meta.variant.clone(),
        warmup_ms,
        cases_total,
        cases_ok,
        cases_error,
        started_at,
        finished_at,
    };

    Ok(EvalOutput {
        predictions,
        manifest,
    })
}

fn read_utf8_file(path: &Path) -> Result<String, EvalError> {
    fs::read_to_string(path).map_err(|e| EvalError::Io(format!("{}: {e}", path.display())))
}

struct PreparedCase {
    vocab_terms: Vec<String>,
    context_turns: Vec<String>,
    plan: DecoderPlan,
}

fn prepare_case(index: usize, case: &EvalCase, meta: &RunMeta) -> Result<PreparedCase, EvalError> {
    let audio_path = resolve_contained_path(&meta.dataset_root, &case.audio)?;
    let format = resolve_audio_format(case.audio_format.as_deref(), &case.audio)?;

    let vocab_terms = match case.vocabulary_file.as_deref() {
        Some(rel) => {
            let path = resolve_contained_path(&meta.dataset_root, rel)?;
            scriber_core::vocabulary::terms(&read_utf8_file(&path)?)
        }
        None => Vec::new(),
    };

    let context_turns = match case.context_file.as_deref() {
        Some(rel) => {
            let path = resolve_contained_path(&meta.dataset_root, rel)?;
            parse_context_turns(&read_utf8_file(&path)?)
        }
        None => Vec::new(),
    };

    if let Some(expected_sha) = case.audio_sha256.as_deref() {
        verify_file_sha256(&audio_path, expected_sha)?;
    }

    let temp_wav = meta.temp_dir.join(format!("eval-decode-{index}.tmp.wav"));
    let plan = plan_decoder(format, meta.platform, &audio_path, &temp_wav);
    Ok(PreparedCase {
        vocab_terms,
        context_turns,
        plan,
    })
}

fn error_row(
    case_id: String,
    audio_ms: Option<f64>,
    trimmed_audio_ms: Option<f64>,
    wall_ms: f64,
    vad_spans: Option<Vec<[f64; 2]>>,
    error: String,
) -> PredictionRow {
    PredictionRow {
        case_id,
        text: String::new(),
        audio_ms,
        trimmed_audio_ms,
        decode_ms: None,
        wall_ms,
        cold: false,
        error: Some(error),
        skipped_silent: false,
        timed: None,
        phrase_count: None,
        vad_spans,
    }
}

fn run_case(
    index: usize,
    case: &EvalCase,
    meta: &RunMeta,
    budgets: scriber_core::speech::HintBudgets,
    transcriber: &dyn Transcriber,
    effects: &mut dyn EvalEffects,
    cold_armed: &mut bool,
) -> PredictionRow {
    let case_start = effects.monotonic_now();
    let prepared = match prepare_case(index, case, meta) {
        Ok(prepared) => prepared,
        Err(e) => {
            let wall_ms = duration_ms_f64(effects.monotonic_now().saturating_sub(case_start));
            return error_row(case.id.clone(), None, None, wall_ms, None, e.to_string());
        }
    };

    let samples = match effects.decode_audio(&prepared.plan) {
        Ok(samples) => samples,
        Err(e) => {
            let wall_ms = duration_ms_f64(effects.monotonic_now().saturating_sub(case_start));
            return error_row(case.id.clone(), None, None, wall_ms, None, e.to_string());
        }
    };

    let audio_ms = samples_to_ms(samples.len());
    let vad_spans = match effects.run_vad(&samples) {
        Ok(spans) => spans.map(|list| list.into_iter().map(|(s, e)| [s, e]).collect()),
        Err(e) => {
            let wall_ms = duration_ms_f64(effects.monotonic_now().saturating_sub(case_start));
            return error_row(
                case.id.clone(),
                Some(audio_ms),
                None,
                wall_ms,
                None,
                e.to_string(),
            );
        }
    };

    if is_silent(&samples) {
        let wall_ms = duration_ms_f64(effects.monotonic_now().saturating_sub(case_start));
        return PredictionRow {
            case_id: case.id.clone(),
            text: String::new(),
            audio_ms: Some(audio_ms),
            trimmed_audio_ms: None,
            decode_ms: None,
            wall_ms,
            cold: false,
            error: None,
            skipped_silent: true,
            timed: None,
            phrase_count: None,
            vad_spans,
        };
    }

    let trimmed = trim_trailing_silence(&samples);
    let trimmed_audio_ms = samples_to_ms(trimmed.len());
    let hint = scriber_core::assemble_transcribe_hint(
        &prepared.vocab_terms,
        &prepared.vocab_terms,
        &prepared.context_turns,
        budgets,
    );

    let decode_start = effects.monotonic_now();
    let decoded = transcriber.transcribe(trimmed, &hint);
    let decode_end = effects.monotonic_now();

    match decoded {
        Ok(transcription) => {
            let cold = *cold_armed;
            *cold_armed = false;
            let (timed, phrase_count) = match &transcription {
                Transcription::Timed(phrases) => (true, Some(phrases.len())),
                Transcription::Untimed(_) => (false, None),
            };
            let text = kept_transcription(trimmed, &transcription).unwrap_or_default();
            let wall_ms = duration_ms_f64(effects.monotonic_now().saturating_sub(case_start));
            PredictionRow {
                case_id: case.id.clone(),
                text,
                audio_ms: Some(audio_ms),
                trimmed_audio_ms: Some(trimmed_audio_ms),
                decode_ms: Some(duration_ms_f64(decode_end.saturating_sub(decode_start))),
                wall_ms,
                cold,
                error: None,
                skipped_silent: false,
                timed: Some(timed),
                phrase_count,
                vad_spans,
            }
        }
        Err(e) => {
            let wall_ms = duration_ms_f64(effects.monotonic_now().saturating_sub(case_start));
            error_row(
                case.id.clone(),
                Some(audio_ms),
                Some(trimmed_audio_ms),
                wall_ms,
                vad_spans,
                e.to_string(),
            )
        }
    }
}

/// Formats `rows` as newline-delimited JSON (one compact JSON object per line,
/// each terminated by `\n`; empty string when `rows` is empty).
///
/// # Errors
///
/// Returns [`serde_json::Error`] if JSON serialization fails.
pub fn format_predictions_jsonl(rows: &[PredictionRow]) -> Result<String, serde_json::Error> {
    let mut out = String::new();
    for row in rows {
        let line = serde_json::to_string(row)?;
        out.push_str(&line);
        out.push('\n');
    }
    Ok(out)
}
