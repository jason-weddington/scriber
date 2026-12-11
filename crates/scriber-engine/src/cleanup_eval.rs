//! Pure cleanup evaluation driver logic for offline guard replay and live
//! [`Cleaner`] evaluations.
//!
//! This module owns CLI parsing, cleanup dataset manifest validation,
//! local/cloud Ollama route resolution, deterministic guard replay over
//! [`scriber_core::cleanup::filter`] and
//! [`scriber_core::cleanup::accept_reply`], live execution over
//! [`scriber_core::cleanup::request`] and [`Cleaner`], cold/warm latency
//! tracking, and the `predictions.jsonl` / `manifest.json` serialization
//! contracts.
//!
//! Environment reads, file I/O, Git subprocesses, and wall/monotonic clocks
//! live in `examples/cleanup_eval.rs`, so every rule here is tested without
//! a running Ollama service or private datasets.

use std::collections::HashSet;
use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

use scriber_core::app_terms::AppTerm;
use scriber_core::cleanup;
use scriber_core::ports::Cleaner;
use serde::{Deserialize, Deserializer, Serialize};
use sha2::{Digest as _, Sha256};

use crate::eval::{Split, duration_ms_f64};
use crate::{CLEANUP_TIMEOUT, DEFAULT_OLLAMA_URL, OLLAMA_CLOUD_PREFIX, OLLAMA_CLOUD_URL, Ollama};

/// Backend label recorded in `manifest.json` for `--mode guards`.
pub const BACKEND_GUARDS: &str = "guards";

/// Backend label recorded in `manifest.json` for local Ollama live runs.
pub const BACKEND_OLLAMA_LOCAL: &str = "ollama-local";

/// Backend label recorded in `manifest.json` for Ollama Cloud live runs.
pub const BACKEND_OLLAMA_CLOUD: &str = "ollama-cloud";

/// Prediction outcome label when `Cleaner::clean` returns an adapter error.
pub const OUTCOME_ERROR: &str = "error";

/// Usage text printed by `examples/cleanup_eval.rs` for `-h` / `--help`.
pub const USAGE: &str = "\
usage: cleanup_eval --dataset <manifest.json> --mode <guards|live> --out <dir> --variant <name> [options]

Required:
  --dataset <path>            Path to cleanup dataset JSON manifest
  --mode <guards|live>        Evaluation mode: guards (offline replay) | live (Ollama)
  --out <dir>                 Output directory for predictions.jsonl and manifest.json
  --variant <name>            Non-empty variant label recorded in manifest.json

Live-only options (rejected in guards mode):
  --model <model>             Cleanup model name (required in live mode; ollama-cloud:<tag> for cloud)
  --prompt-file <path>        Override default cleanup::PROMPT with UTF-8 prompt file
  --ollama-url <url>          Local Ollama server URL (default: http://127.0.0.1:11434)
  --ollama-cloud-url <url>    Ollama Cloud base URL (default: https://ollama.com)
  --no-warmup                 Explicit no-warmup flag for parity with eval (first live attempt is cold)

Other:
  -h, --help                  Show this help text";

/// Why a cleanup evaluation failed before completing.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CleanupEvalError {
    /// Invalid CLI arguments, missing required flags, or invalid mode/flag combination.
    #[error("{0}")]
    Cli(String),
    /// Invalid dataset JSON or schema validation failure.
    #[error("{0}")]
    Dataset(String),
    /// Invalid live route, missing credentials, or invalid provenance/run metadata.
    #[error("{0}")]
    Config(String),
}

/// Evaluation mode for the `cleanup_eval` driver.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// Offline deterministic guard replay against each case's `replay_reply`.
    Guards,
    /// Live LLM cleanup evaluation through a [`Cleaner`] adapter.
    Live,
}

impl Mode {
    /// Canonical lowercase mode name (`"guards"` or `"live"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Guards => "guards",
            Self::Live => "live",
        }
    }

    /// Parses a supported mode name (`"guards"` or `"live"`).
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "guards" => Some(Self::Guards),
            "live" => Some(Self::Live),
            _ => None,
        }
    }
}

/// Parsed CLI action for the `cleanup_eval` driver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliAction {
    /// Print [`USAGE`] and exit 0.
    Help,
    /// Execute a cleanup evaluation run with validated arguments.
    Run(CliArgs),
}

/// Validated command-line arguments for the `cleanup_eval` driver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliArgs {
    /// Path to the cleanup dataset JSON manifest.
    pub dataset: PathBuf,
    /// Evaluation mode (`guards` or `live`).
    pub mode: Mode,
    /// Output directory for `predictions.jsonl` and `manifest.json`.
    pub out: PathBuf,
    /// Non-empty variant label recorded in `manifest.json`.
    pub variant: String,
    /// Requested cleanup model (required in `live` mode, forbidden in `guards` mode).
    pub model: Option<String>,
    /// Optional custom system prompt file (`live` mode only).
    pub prompt_file: Option<PathBuf>,
    /// Optional local Ollama server base URL override (`live` mode only).
    pub ollama_url: Option<String>,
    /// Optional Ollama Cloud base URL override (`live` mode only).
    pub ollama_cloud_url: Option<String>,
    /// Explicit no-warmup flag accepted in `live` mode for parity with `eval`.
    pub no_warmup: bool,
}

fn next_value<'a>(
    iter: &mut std::slice::Iter<'_, &'a str>,
    flag: &str,
) -> Result<&'a str, CleanupEvalError> {
    let value = iter
        .next()
        .copied()
        .ok_or_else(|| CleanupEvalError::Cli(format!("missing value for {flag}")))?;
    if value.trim().is_empty() {
        return Err(CleanupEvalError::Cli(format!("empty value for {flag}")));
    }
    Ok(value)
}

/// Parses CLI arguments (excluding `argv[0]`) into a [`CliAction`].
///
/// # Errors
///
/// Returns [`CleanupEvalError::Cli`] on missing required flags (`--dataset`,
/// `--mode`, `--out`, `--variant`, and `--model` in `live` mode), missing or
/// blank flag values, unknown arguments, unsupported `--mode` values, or any
/// live-only option (`--model`, `--prompt-file`, `--ollama-url`,
/// `--ollama-cloud-url`, `--no-warmup`) passed in `guards` mode.
pub fn parse_cli(args: &[&str]) -> Result<CliAction, CleanupEvalError> {
    let mut iter = args.iter();
    let mut dataset: Option<PathBuf> = None;
    let mut mode: Option<Mode> = None;
    let mut out: Option<PathBuf> = None;
    let mut variant: Option<String> = None;
    let mut model: Option<String> = None;
    let mut prompt_file: Option<PathBuf> = None;
    let mut ollama_url: Option<String> = None;
    let mut ollama_cloud_url: Option<String> = None;
    let mut no_warmup = false;

    while let Some(&arg) = iter.next() {
        match arg {
            "-h" | "--help" => return Ok(CliAction::Help),
            "--dataset" => {
                dataset = Some(PathBuf::from(next_value(&mut iter, "--dataset")?));
            }
            "--mode" => {
                let raw = next_value(&mut iter, "--mode")?;
                mode =
                    Some(Mode::parse(raw).ok_or_else(|| {
                        CleanupEvalError::Cli(format!("unsupported mode: {raw}"))
                    })?);
            }
            "--out" => out = Some(PathBuf::from(next_value(&mut iter, "--out")?)),
            "--variant" => variant = Some(next_value(&mut iter, "--variant")?.to_string()),
            "--model" => model = Some(next_value(&mut iter, "--model")?.to_string()),
            "--prompt-file" => {
                prompt_file = Some(PathBuf::from(next_value(&mut iter, "--prompt-file")?));
            }
            "--ollama-url" => {
                ollama_url = Some(next_value(&mut iter, "--ollama-url")?.to_string());
            }
            "--ollama-cloud-url" => {
                ollama_cloud_url = Some(next_value(&mut iter, "--ollama-cloud-url")?.to_string());
            }
            "--no-warmup" => no_warmup = true,
            other => return Err(CleanupEvalError::Cli(format!("unknown argument: {other}"))),
        }
    }

    let dataset =
        dataset.ok_or_else(|| CleanupEvalError::Cli("missing required flag --dataset".into()))?;
    let mode = mode.ok_or_else(|| CleanupEvalError::Cli("missing required flag --mode".into()))?;
    let out = out.ok_or_else(|| CleanupEvalError::Cli("missing required flag --out".into()))?;
    let variant =
        variant.ok_or_else(|| CleanupEvalError::Cli("missing required flag --variant".into()))?;

    match mode {
        Mode::Guards => {
            if model.is_some() {
                return Err(CleanupEvalError::Cli(
                    "--model is only allowed in live mode".into(),
                ));
            }
            if prompt_file.is_some() {
                return Err(CleanupEvalError::Cli(
                    "--prompt-file is only allowed in live mode".into(),
                ));
            }
            if ollama_url.is_some() {
                return Err(CleanupEvalError::Cli(
                    "--ollama-url is only allowed in live mode".into(),
                ));
            }
            if ollama_cloud_url.is_some() {
                return Err(CleanupEvalError::Cli(
                    "--ollama-cloud-url is only allowed in live mode".into(),
                ));
            }
            if no_warmup {
                return Err(CleanupEvalError::Cli(
                    "--no-warmup is only allowed in live mode".into(),
                ));
            }
        }
        Mode::Live => {
            if model.is_none() {
                return Err(CleanupEvalError::Cli(
                    "missing required flag --model for live mode".into(),
                ));
            }
        }
    }

    Ok(CliAction::Run(CliArgs {
        dataset,
        mode,
        out,
        variant,
        model,
        prompt_file,
        ollama_url,
        ollama_cloud_url,
        no_warmup,
    }))
}

fn deserialize_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

/// Top-level cleanup evaluation dataset manifest.
///
/// Extra top-level and per-case metadata fields are ignored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanupDataset {
    /// Non-empty schema/dataset version label (for example `"v1"`).
    pub version: String,
    /// Ordered list of cleanup evaluation cases.
    pub cases: Vec<CleanupCase>,
}

/// One case in a [`CleanupDataset`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanupCase {
    /// Unique, non-empty case identifier across the entire dataset.
    pub id: String,
    /// Dataset split (`"calibration"` or `"holdout"`).
    pub split: String,
    /// Classification tags propagated verbatim to `predictions.jsonl`.
    pub tags: Vec<String>,
    /// Raw Whisper transcript input.
    pub raw: String,
    /// Glossary terms passed to cleanup requests and guards.
    pub terms: Vec<String>,
    /// Optional embedder app terms with spoken forms (defaults to empty).
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub app_terms: Vec<AppTerm>,
    /// Optional structured reply replayed in `guards` mode.
    #[serde(default)]
    pub replay_reply: Option<cleanup::Reply>,
}

/// Parses and validates a cleanup dataset JSON manifest string.
///
/// Unknown top-level and per-case keys are ignored. Validates that `version`
/// is non-empty, every case has a non-empty unique `id`, a supported `split`
/// (`"calibration"` or `"holdout"`), and well-typed `tags`, `raw`, `terms`,
/// optional `app_terms`, and optional `replay_reply`.
///
/// # Errors
///
/// Returns [`CleanupEvalError::Dataset`] if JSON parsing or any validation
/// rule fails.
pub fn parse_dataset(json: &str) -> Result<CleanupDataset, CleanupEvalError> {
    let dataset: CleanupDataset =
        serde_json::from_str(json).map_err(|e| CleanupEvalError::Dataset(e.to_string()))?;
    if dataset.version.trim().is_empty() {
        return Err(CleanupEvalError::Dataset(
            "dataset version must be non-empty".to_string(),
        ));
    }
    let mut seen_ids = HashSet::with_capacity(dataset.cases.len());
    for case in &dataset.cases {
        if case.id.trim().is_empty() {
            return Err(CleanupEvalError::Dataset(
                "case id must be non-empty".to_string(),
            ));
        }
        if !seen_ids.insert(case.id.as_str()) {
            return Err(CleanupEvalError::Dataset(format!(
                "duplicate case id: {}",
                case.id
            )));
        }
        if Split::parse(&case.split).is_none() {
            return Err(CleanupEvalError::Dataset(format!(
                "case {}: unsupported split {}",
                case.id, case.split
            )));
        }
    }
    Ok(dataset)
}

/// Computes the 64-character lowercase hexadecimal SHA-256 digest of `bytes`.
#[must_use]
pub fn sha256_bytes(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .flat_map(|b| [b >> 4, b & 0x0f])
        .filter_map(|nibble| char::from_digit(u32::from(nibble), 16))
        .collect()
}

/// Resolves `(scriber_commit, scriber_dirty)` from `SCRIBER_COMMIT`,
/// `git rev-parse HEAD`, and `git status --porcelain`.
///
/// # Errors
///
/// Returns [`CleanupEvalError::Config`] when neither `env_commit` nor
/// `git_head` supplies a commit identifier.
pub fn resolve_provenance(
    env_commit: Option<&str>,
    git_head: Option<&str>,
    git_status: Option<&str>,
) -> Result<(String, bool), CleanupEvalError> {
    crate::eval::resolve_provenance(env_commit, git_head, git_status)
        .map_err(|e| CleanupEvalError::Config(e.to_string()))
}

/// Resolves a non-empty host label from ordered candidate values, falling back
/// to `"unknown"` when every candidate is absent or blank.
#[must_use]
pub fn resolve_host(candidates: &[Option<&str>]) -> String {
    candidates
        .iter()
        .find_map(|candidate| candidate.map(str::trim).filter(|s| !s.is_empty()))
        .unwrap_or("unknown")
        .to_string()
}

/// Extracts the `YYYY-MM-DD` UTC date prefix from an RFC 3339 timestamp.
///
/// # Errors
///
/// Returns [`CleanupEvalError::Config`] if `rfc3339` does not begin with a
/// valid `YYYY-MM-DD` date prefix.
pub fn utc_date_from_rfc3339(rfc3339: &str) -> Result<String, CleanupEvalError> {
    let date = rfc3339
        .get(..10)
        .ok_or_else(|| CleanupEvalError::Config(format!("invalid UTC timestamp: {rfc3339}")))?;
    let valid = date.bytes().enumerate().all(|(i, b)| match i {
        4 | 7 => b == b'-',
        _ => b.is_ascii_digit(),
    });
    if !valid {
        return Err(CleanupEvalError::Config(format!(
            "invalid UTC date prefix in timestamp: {rfc3339}"
        )));
    }
    Ok(date.to_string())
}

/// Formats the canonical `manifest.json` run identifier (`<date>-<host>-<backend>-<variant>`).
#[must_use]
pub fn format_run_id(date: &str, host: &str, backend: &str, variant: &str) -> String {
    format!("{date}-{host}-{backend}-{variant}")
}

/// Parses a requested `--mode live` model into `(backend, request_model)`,
/// stripping `ollama-cloud:` for cloud routes.
fn parse_live_model(model: &str) -> Result<(&'static str, &str), CleanupEvalError> {
    if let Some(tag) = model.strip_prefix(OLLAMA_CLOUD_PREFIX) {
        let tag = tag.trim();
        if tag.is_empty() {
            return Err(CleanupEvalError::Config(
                "empty Ollama Cloud model tag after ollama-cloud:".to_string(),
            ));
        }
        Ok((BACKEND_OLLAMA_CLOUD, tag))
    } else {
        let trimmed = model.trim();
        if trimmed.is_empty() {
            return Err(CleanupEvalError::Config(
                "model must be non-empty".to_string(),
            ));
        }
        Ok((BACKEND_OLLAMA_LOCAL, trimmed))
    }
}

/// Resolved Ollama endpoint and model for a `--mode live` run.
#[derive(Clone, PartialEq, Eq)]
pub enum OllamaTarget {
    /// Local Ollama server ([`DEFAULT_OLLAMA_URL`] unless overridden).
    Local {
        /// Base URL of the local Ollama server.
        url: String,
        /// Model name sent in `/api/chat` requests.
        model: String,
    },
    /// Authenticated Ollama Cloud endpoint ([`OLLAMA_CLOUD_URL`] unless overridden).
    Cloud {
        /// Base URL of the Ollama Cloud endpoint.
        url: String,
        /// Cloud model tag with the `ollama-cloud:` prefix stripped.
        model: String,
        /// Non-blank bearer API key (redacted in [`fmt::Debug`]).
        api_key: String,
    },
}

impl fmt::Debug for OllamaTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Local { url, model } => f
                .debug_struct("OllamaTarget::Local")
                .field("url", url)
                .field("model", model)
                .finish(),
            Self::Cloud { url, model, .. } => f
                .debug_struct("OllamaTarget::Cloud")
                .field("url", url)
                .field("model", model)
                .field("api_key", &"[REDACTED]")
                .finish(),
        }
    }
}

impl OllamaTarget {
    /// Builds the concrete [`Ollama`] adapter configured with [`CLEANUP_TIMEOUT`].
    #[must_use]
    pub fn build_adapter(&self) -> Ollama {
        match self {
            Self::Local { url, model } => Ollama::with_timeout(url, model, CLEANUP_TIMEOUT),
            Self::Cloud {
                url,
                model,
                api_key,
            } => Ollama::cloud_with_url(url, model, CLEANUP_TIMEOUT, api_key),
        }
    }

    /// Model name sent in `/api/chat` requests (cloud prefix stripped).
    #[must_use]
    pub fn request_model(&self) -> &str {
        match self {
            Self::Local { model, .. } | Self::Cloud { model, .. } => model,
        }
    }

    /// Backend identifier recorded in `manifest.json`.
    #[must_use]
    pub const fn backend(&self) -> &'static str {
        match self {
            Self::Local { .. } => BACKEND_OLLAMA_LOCAL,
            Self::Cloud { .. } => BACKEND_OLLAMA_CLOUD,
        }
    }
}

/// Resolves whether a live run targets local Ollama or authenticated Ollama
/// Cloud from `model`'s prefix, applying optional URL overrides and refusing
/// cloud routes when `cloud_api_key` is absent or blank.
///
/// # Errors
///
/// Returns [`CleanupEvalError::Config`] when `model` is blank, has an empty
/// tag after `ollama-cloud:`, or targets Ollama Cloud without a non-blank API
/// key.
pub fn resolve_ollama_target(
    model: &str,
    ollama_url: Option<&str>,
    ollama_cloud_url: Option<&str>,
    cloud_api_key: Option<&str>,
) -> Result<OllamaTarget, CleanupEvalError> {
    let (backend, request_model) = parse_live_model(model)?;
    if backend == BACKEND_OLLAMA_CLOUD {
        let api_key = cloud_api_key
            .filter(|k| !k.trim().is_empty())
            .ok_or_else(|| {
                CleanupEvalError::Config(
                    "OLLAMA_API_KEY must be set for ollama-cloud: models".to_string(),
                )
            })?;
        Ok(OllamaTarget::Cloud {
            url: ollama_cloud_url.unwrap_or(OLLAMA_CLOUD_URL).to_string(),
            model: request_model.to_string(),
            api_key: api_key.to_string(),
        })
    } else {
        Ok(OllamaTarget::Local {
            url: ollama_url.unwrap_or(DEFAULT_OLLAMA_URL).to_string(),
            model: request_model.to_string(),
        })
    }
}

/// Caller-supplied monotonic and UTC clocks for [`run_guards`] and [`run_live`].
pub trait EvalClock {
    /// Monotonic elapsed time since an arbitrary epoch, for per-attempt latency.
    fn monotonic_now(&mut self) -> Duration;

    /// Current UTC wall-clock timestamp formatted as RFC 3339 (for example `2026-12-11T22:00:00Z`).
    fn utc_now(&mut self) -> String;
}

/// Static provenance metadata shared by [`run_guards`] and [`run_live`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunMeta {
    /// Scriber git commit SHA (non-empty).
    pub scriber_commit: String,
    /// Whether the git working tree is dirty.
    pub scriber_dirty: bool,
    /// 64-character lowercase hex SHA-256 of the raw dataset JSON bytes (non-empty).
    pub dataset_sha256: String,
    /// Non-empty variant label.
    pub variant: String,
    /// Non-empty host identifier.
    pub host: String,
}

/// Live-mode model and prompt configuration passed to [`run_live`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveConfig {
    /// Requested model string recorded in `manifest.json` (may carry `ollama-cloud:`).
    pub model: String,
    /// Effective system prompt text (`cleanup::PROMPT` or loaded from `--prompt-file`).
    pub system_prompt: String,
}

/// One JSONL record written to `<out>/predictions.jsonl`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PredictionRow {
    /// Dataset case identifier (`CleanupCase::id`).
    pub id: String,
    /// Dataset split (`"calibration"` or `"holdout"`).
    pub split: String,
    /// Case classification tags copied from the dataset.
    pub tags: Vec<String>,
    /// Case outcome: `"cleaned"`, `"unchanged"`, `"rejected-<reason>"`, or `"error"`.
    pub outcome: String,
    /// Final transcript emitted by Scriber (raw transcript on rejection or error).
    pub final_transcript: String,
    /// `true` only on the first live attempt (including on error); `false` on
    /// subsequent live attempts and on all `guards` rows.
    pub cold: bool,
    /// Elapsed monotonic latency for this case attempt in milliseconds.
    pub latency_ms: f64,
    /// Adapter error message when `outcome == "error"`; omitted otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Filtered transcript produced by `cleanup::filter` (`guards` mode only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filtered_transcript: Option<String>,
    /// Number of bogus replacements reverted by `cleanup::filter` (`guards` mode only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reverted_count: Option<usize>,
    /// New terms returned by `cleanup::accept_reply` (`guards` mode only; empty on rejection).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub learned: Option<Vec<String>>,
    /// Original structured reply returned by `Cleaner::clean` (`live` mode only; omitted on error).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm_reply: Option<cleanup::Reply>,
}

/// Run-level provenance and counts written to `<out>/manifest.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanupManifest {
    /// Non-empty run identifier (`<date>-<host>-<backend>-<variant>`).
    pub run_id: String,
    /// UTC run date (`YYYY-MM-DD`).
    pub date: String,
    /// `version` field from the input [`CleanupDataset`].
    pub dataset_version: String,
    /// 64-character lowercase hex SHA-256 of the raw input dataset JSON bytes.
    pub dataset_sha256: String,
    /// Scriber git commit SHA (or `SCRIBER_COMMIT`).
    pub scriber_commit: String,
    /// Whether the git working tree had uncommitted changes.
    pub scriber_dirty: bool,
    /// Non-empty variant label from `--variant`.
    pub variant: String,
    /// Evaluation mode (`"guards"` or `"live"`).
    pub mode: Mode,
    /// Requested cleanup model in `live` mode, or `None` (`null`) in `guards` mode.
    pub model: Option<String>,
    /// 64-character lowercase hex SHA-256 of the effective prompt in `live`
    /// mode, or `None` (`null`) in `guards` mode.
    pub prompt_sha256: Option<String>,
    /// Non-empty host identifier.
    pub host: String,
    /// Non-empty backend identifier (`"guards"`, `"ollama-local"`, or `"ollama-cloud"`).
    pub backend: String,
    /// Number of cases that completed without an adapter error (including guard rejections).
    pub cases_ok: usize,
    /// Number of cases that failed with an adapter error (`outcome == "error"`).
    pub cases_error: usize,
}

impl CleanupManifest {
    /// Process exit code for the completed run: `0` when no adapter errors
    /// occurred, `2` when at least one case failed with an adapter error.
    #[must_use]
    pub const fn exit_code(&self) -> u8 {
        if self.cases_error > 0 { 2 } else { 0 }
    }
}

/// Complete output of a cleanup evaluation run.
#[derive(Debug, Clone, PartialEq)]
pub struct CleanupEvalOutput {
    /// Per-case prediction rows in dataset input order.
    pub predictions: Vec<PredictionRow>,
    /// Run-level manifest whose counts match `predictions`.
    pub manifest: CleanupManifest,
}

fn validate_meta(dataset: &CleanupDataset, meta: &RunMeta) -> Result<(), CleanupEvalError> {
    if dataset.version.trim().is_empty() {
        return Err(CleanupEvalError::Config(
            "dataset version must be non-empty".to_string(),
        ));
    }
    if meta.scriber_commit.trim().is_empty() {
        return Err(CleanupEvalError::Config(
            "scriber_commit must be non-empty".to_string(),
        ));
    }
    if meta.dataset_sha256.trim().is_empty() {
        return Err(CleanupEvalError::Config(
            "dataset_sha256 must be non-empty".to_string(),
        ));
    }
    if meta.variant.trim().is_empty() {
        return Err(CleanupEvalError::Config(
            "variant must be non-empty".to_string(),
        ));
    }
    if meta.host.trim().is_empty() {
        return Err(CleanupEvalError::Config(
            "host must be non-empty".to_string(),
        ));
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "private builder assembling every CleanupManifest field directly from validated run state"
)]
fn build_manifest(
    dataset: &CleanupDataset,
    meta: &RunMeta,
    date: &str,
    mode: Mode,
    model: Option<String>,
    prompt_sha256: Option<String>,
    backend: &str,
    predictions: &[PredictionRow],
) -> CleanupManifest {
    let cases_error = predictions.iter().filter(|row| row.error.is_some()).count();
    let cases_ok = predictions.len().saturating_sub(cases_error);
    CleanupManifest {
        run_id: format_run_id(date, &meta.host, backend, &meta.variant),
        date: date.to_string(),
        dataset_version: dataset.version.clone(),
        dataset_sha256: meta.dataset_sha256.clone(),
        scriber_commit: meta.scriber_commit.clone(),
        scriber_dirty: meta.scriber_dirty,
        variant: meta.variant.clone(),
        mode,
        model,
        prompt_sha256,
        host: meta.host.clone(),
        backend: backend.to_string(),
        cases_ok,
        cases_error,
    }
}

/// Runs deterministic offline guard evaluation over `dataset` using
/// [`cleanup::filter`] and [`cleanup::accept_reply`] with no cleaner or network
/// access.
///
/// Cases without a `replay_reply` default to [`cleanup::Reply::new`] on `raw`.
/// All emitted rows have `cold: false`.
///
/// # Errors
///
/// Returns [`CleanupEvalError::Config`] when required provenance fields or the
/// clock's UTC timestamp are invalid.
pub fn run_guards(
    dataset: &CleanupDataset,
    meta: &RunMeta,
    clock: &mut dyn EvalClock,
) -> Result<CleanupEvalOutput, CleanupEvalError> {
    validate_meta(dataset, meta)?;
    let date = utc_date_from_rfc3339(&clock.utc_now())?;
    let mut predictions = Vec::with_capacity(dataset.cases.len());

    for case in &dataset.cases {
        let t0 = clock.monotonic_now();
        let reply = case
            .replay_reply
            .clone()
            .unwrap_or_else(|| cleanup::Reply::new(&case.raw));
        let filtered = cleanup::filter(&case.raw, &reply, &case.app_terms);
        let reverted_count = reply
            .replacements
            .len()
            .saturating_sub(filtered.replacements.len());
        let (outcome, final_transcript, learned) =
            match cleanup::accept_reply(&case.raw, &reply, &case.terms, &case.app_terms) {
                Ok((clean, learned)) => {
                    let label = if clean == case.raw {
                        cleanup::UNCHANGED
                    } else {
                        cleanup::CLEANED
                    };
                    (label.to_string(), clean, learned)
                }
                Err(reject) => (reject.label().to_string(), case.raw.clone(), Vec::new()),
            };
        let t1 = clock.monotonic_now();

        predictions.push(PredictionRow {
            id: case.id.clone(),
            split: case.split.clone(),
            tags: case.tags.clone(),
            outcome,
            final_transcript,
            cold: false,
            latency_ms: duration_ms_f64(t1.saturating_sub(t0)),
            error: None,
            filtered_transcript: Some(filtered.transcript),
            reverted_count: Some(reverted_count),
            learned: Some(learned),
            llm_reply: None,
        });
    }

    let manifest = build_manifest(
        dataset,
        meta,
        &date,
        Mode::Guards,
        None,
        None,
        BACKEND_GUARDS,
        &predictions,
    );
    Ok(CleanupEvalOutput {
        predictions,
        manifest,
    })
}

/// Runs live cleanup evaluation over `dataset` by submitting one
/// [`cleanup::request`] per case through [`Cleaner::clean`] with
/// `live.system_prompt` and judging the original [`cleanup::Reply`] via
/// [`cleanup::accept_reply`].
///
/// The first attempt is always marked `cold: true` (including when
/// [`Cleaner::clean`] returns an error) and subsequent attempts `cold: false`.
/// Adapter errors record `outcome: "error"` and fall back to `case.raw` as
/// `final_transcript` so remaining cases still run.
///
/// # Errors
///
/// Returns [`CleanupEvalError::Config`] when provenance metadata, model
/// routing, system prompt, or the clock's UTC timestamp are invalid.
pub fn run_live(
    dataset: &CleanupDataset,
    meta: &RunMeta,
    live: &LiveConfig,
    cleaner: &dyn Cleaner,
    clock: &mut dyn EvalClock,
) -> Result<CleanupEvalOutput, CleanupEvalError> {
    validate_meta(dataset, meta)?;
    let (backend, request_model) = parse_live_model(&live.model)?;
    if live.system_prompt.trim().is_empty() {
        return Err(CleanupEvalError::Config(
            "system prompt must be non-empty".to_string(),
        ));
    }
    let date = utc_date_from_rfc3339(&clock.utc_now())?;
    let prompt_sha256 = sha256_bytes(live.system_prompt.as_bytes());
    let mut predictions = Vec::with_capacity(dataset.cases.len());
    let mut first_attempt = true;

    for case in &dataset.cases {
        let cold = first_attempt;
        first_attempt = false;
        let request = cleanup::request(&case.raw, &case.terms, &case.app_terms);
        let t0 = clock.monotonic_now();
        let response = cleaner.clean(request_model, &live.system_prompt, &request);
        let t1 = clock.monotonic_now();
        let latency_ms = duration_ms_f64(t1.saturating_sub(t0));

        let row = match response {
            Ok(reply) => {
                let (outcome, final_transcript) =
                    match cleanup::accept_reply(&case.raw, &reply, &case.terms, &case.app_terms) {
                        Ok((clean, _learned)) => {
                            let label = if clean == case.raw {
                                cleanup::UNCHANGED
                            } else {
                                cleanup::CLEANED
                            };
                            (label.to_string(), clean)
                        }
                        Err(reject) => (reject.label().to_string(), case.raw.clone()),
                    };
                PredictionRow {
                    id: case.id.clone(),
                    split: case.split.clone(),
                    tags: case.tags.clone(),
                    outcome,
                    final_transcript,
                    cold,
                    latency_ms,
                    error: None,
                    filtered_transcript: None,
                    reverted_count: None,
                    learned: None,
                    llm_reply: Some(reply),
                }
            }
            Err(err) => PredictionRow {
                id: case.id.clone(),
                split: case.split.clone(),
                tags: case.tags.clone(),
                outcome: OUTCOME_ERROR.to_string(),
                final_transcript: case.raw.clone(),
                cold,
                latency_ms,
                error: Some(err.0),
                filtered_transcript: None,
                reverted_count: None,
                learned: None,
                llm_reply: None,
            },
        };
        predictions.push(row);
    }

    let manifest = build_manifest(
        dataset,
        meta,
        &date,
        Mode::Live,
        Some(live.model.trim().to_string()),
        Some(prompt_sha256),
        backend,
        &predictions,
    );
    Ok(CleanupEvalOutput {
        predictions,
        manifest,
    })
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

/// Formats `manifest` as pretty-printed JSON terminated by `\n`.
///
/// # Errors
///
/// Returns [`serde_json::Error`] if JSON serialization fails.
pub fn format_manifest_json(manifest: &CleanupManifest) -> Result<String, serde_json::Error> {
    let mut out = serde_json::to_string_pretty(manifest)?;
    out.push('\n');
    Ok(out)
}
