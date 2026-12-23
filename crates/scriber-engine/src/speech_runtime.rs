//! `transcribe-cpp` speech runtime adapter, device discovery/selection,
//! capability-budgeted option mapping, output conversion and streaming
//! artifact verification.
//!
//! Model- and backend-asset-dependent FFI calls are isolated in [`native`];
//! every policy, parsing, mapping and lifecycle rule lives here and is tested
//! without model files.

mod native;

use std::fmt;
use std::fs::File;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use scriber_core::download::Source;
use scriber_core::ports::{Phrase, PortError, TranscribeHint, Transcriber, Transcription};
use scriber_core::speech::{Backend as PolicyBackend, SpeechModel, Timing};
use scriber_core::sync::lock;
use sha2::{Digest as _, Sha256};
use transcribe_cpp::{
    Backend as NativeBackend, RunExtension, RunOptions, Segment, TimestampKind, Token, Transcript,
    VadInfo as NativeVadInfo, VadOptions, VadResult, VadSegment, WhisperRunOptions,
};

use crate::extract::{RATE, VadSettings};

pub use native::{compute_devices, vad_spans};

/// 16 kHz samples per millisecond (`RATE / 1000`).
pub(crate) const SAMPLES_PER_MS: usize = 16;

/// Streaming buffer size for catalog SHA-256 verification.
const VERIFY_CHUNK_BYTES: usize = 65_536;

/// Verification state of a model artifact on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelInstallState {
    /// No file exists at the catalog destination.
    Missing,
    /// An entry exists at the catalog destination (or the destination could
    /// not be inspected or opened with an error other than not-found), is not
    /// a regular file, could not be read, or its size or SHA-256 digest does
    /// not match the pinned catalog specification.
    Invalid,
    /// The file matched the pinned catalog size and SHA-256 digest.
    Verified,
    /// The catalog destination was not inspected (for example under
    /// [`crate::ModelSource::Local`] or an injected test transcriber).
    Unchecked,
}

/// Verify a pinned local artifact by exact byte length and SHA-256.
#[must_use]
pub fn verify_artifact(path: &Path, source: &Source) -> ModelInstallState {
    verify_file(path, source.bytes, &source.sha256)
}

/// Input sample rate and the number of samples per VAD probability.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VadInfo {
    /// Input PCM samples per second.
    pub sample_rate: u32,
    /// Input samples represented by one probability.
    pub frame_samples: usize,
}

/// Speech probabilities in stream order.
#[derive(Debug, Clone, PartialEq)]
pub struct VadFrames {
    /// One speech probability per scored frame.
    pub probs: Vec<f32>,
    /// Zero-based stream position in frames, even when no frames were emitted.
    pub first_frame: u64,
}

impl TryFrom<VadResult> for VadFrames {
    type Error = PortError;

    fn try_from(result: VadResult) -> Result<Self, PortError> {
        let first_frame = u64::try_from(result.first_frame)
            .map_err(|_| PortError("invalid VAD first frame index".into()))?;
        Ok(Self {
            probs: result.probs,
            first_frame,
        })
    }
}

trait LoadedVadSession: Send {
    fn feed(&mut self, samples: &[f32]) -> Result<VadResult, PortError>;
    fn flush(&mut self) -> Result<VadResult, PortError>;
    fn reset(&mut self);
}

trait NativeVadLoader {
    fn load(&self, path: &Path) -> Result<(NativeVadInfo, Box<dyn LoadedVadSession>), PortError>;
}

/// A resident Silero model and streaming VAD session.
pub struct VadRuntime {
    info: VadInfo,
    session: Box<dyn LoadedVadSession>,
}

impl fmt::Debug for VadRuntime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VadRuntime")
            .field("info", &self.info)
            .finish_non_exhaustive()
    }
}

impl VadRuntime {
    /// Load a Silero model and open one streaming session.
    ///
    /// # Errors
    /// Returns a [`PortError`] on model or session initialization failure or
    /// invalid model metadata.
    pub fn load(path: impl AsRef<Path>) -> Result<Self, PortError> {
        Self::load_with(path.as_ref(), &native::RealVadLoader)
    }

    fn load_with(path: &Path, loader: &dyn NativeVadLoader) -> Result<Self, PortError> {
        let (raw, session) = loader.load(path)?;
        let (Ok(sample_rate @ 1..), Ok(frame_samples @ 1..)) = (
            u32::try_from(raw.sample_rate),
            usize::try_from(raw.frame_samples),
        ) else {
            return Err(PortError("invalid VAD model metadata".into()));
        };
        let info = VadInfo {
            sample_rate,
            frame_samples,
        };
        Ok(Self { info, session })
    }

    /// The loaded model’s PCM rate and frame size.
    #[must_use]
    pub const fn info(&self) -> VadInfo {
        self.info
    }

    /// Feed mono floating-point PCM at the rate in [`Self::info`].
    /// Incomplete frames are buffered by the session.
    ///
    /// # Errors
    /// Returns a [`PortError`] if inference fails or returns an invalid index.
    pub fn feed(&mut self, samples: &[f32]) -> Result<VadFrames, PortError> {
        self.session.feed(samples)?.try_into()
    }

    /// Score any buffered partial frame with zero padding, then reset.
    ///
    /// # Errors
    /// Returns a [`PortError`] if inference fails or returns an invalid index.
    pub fn flush(&mut self) -> Result<VadFrames, PortError> {
        self.session.flush()?.try_into()
    }

    /// Discard buffered audio and reset the stream to frame zero.
    pub fn reset(&mut self) {
        self.session.reset();
    }
}

/// Supported hardware compute backends for explicit [`DeviceSelection`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DeviceBackend {
    /// Apple Metal GPU backend.
    Metal,
    /// Vulkan GPU backend.
    Vulkan,
}

impl DeviceBackend {
    /// Canonical lowercase name (`"metal"` or `"vulkan"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Metal => "metal",
            Self::Vulkan => "vulkan",
        }
    }

    pub(crate) const fn to_transcribe_backend(self) -> NativeBackend {
        match self {
            Self::Metal => NativeBackend::Metal,
            Self::Vulkan => NativeBackend::Vulkan,
        }
    }
}

impl fmt::Display for DeviceBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for DeviceBackend {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "metal" => Ok(Self::Metal),
            "vulkan" => Ok(Self::Vulkan),
            other => Err(format!(
                "unknown device backend {other:?}: expected \"metal\" or \"vulkan\""
            )),
        }
    }
}

/// Explicit compute-device selector: backend plus canonical lowercase PCI
/// Bus/Device/Function identifier (`dddd:bb:dd.f`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DeviceSelection {
    /// Compute backend (`metal` or `vulkan`).
    pub backend: DeviceBackend,
    /// Canonical lowercase PCI BDF (`dddd:bb:dd.f`).
    pub device_id: String,
}

impl DeviceSelection {
    /// Validates and canonicalizes a backend plus PCI BDF identifier.
    ///
    /// # Errors
    ///
    /// Returns a human-readable error when `device_id` is not a valid PCI BDF.
    pub fn new(backend: DeviceBackend, device_id: &str) -> Result<Self, String> {
        let canonical = canonical_pci_bdf(device_id).ok_or_else(|| {
            format!(
                "invalid PCI device id {device_id:?}: expected <dddd:bb:dd.f> in hex \
                 with device 00..=1f and function 0..=7"
            )
        })?;
        Ok(Self {
            backend,
            device_id: canonical,
        })
    }

    /// Parses `<backend>@<dddd:bb:dd.f>` (case-insensitive hex normalized to
    /// lowercase).
    ///
    /// # Errors
    ///
    /// Returns a human-readable error on missing `@`, unknown backend, numeric
    /// index, or malformed / out-of-range PCI BDF.
    pub fn parse(spec: &str) -> Result<Self, String> {
        let Some((raw_backend, raw_id)) = spec.split_once('@') else {
            return Err(format!(
                "invalid device selector {spec:?}: expected <backend>@<dddd:bb:dd.f>"
            ));
        };
        let backend = DeviceBackend::from_str(raw_backend)?;
        Self::new(backend, raw_id)
    }
}

impl fmt::Display for DeviceSelection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}@{}", self.backend, self.device_id)
    }
}

impl FromStr for DeviceSelection {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

/// Validates a PCI Bus/Device/Function identifier (`dddd:bb:dd.f` in ASCII hex,
/// device `0x00..=0x1f`, function `0x0..=0x7`) and normalizes it to lowercase.
#[must_use]
pub(crate) fn canonical_pci_bdf(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    if bytes.len() != 12 {
        return None;
    }
    let sep1 = *bytes.get(4)?;
    let sep2 = *bytes.get(7)?;
    let sep3 = *bytes.get(10)?;
    if sep1 != b':' || sep2 != b':' || sep3 != b'.' {
        return None;
    }
    let domain = raw.get(0..4)?;
    let bus = raw.get(5..7)?;
    let dev = raw.get(8..10)?;
    let func = raw.get(11..12)?;
    if !(domain.bytes().all(|b| b.is_ascii_hexdigit())
        && bus.bytes().all(|b| b.is_ascii_hexdigit())
        && dev.bytes().all(|b| b.is_ascii_hexdigit())
        && func.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return None;
    }
    let dev_num = u8::from_str_radix(dev, 16).ok()?;
    let func_num = u8::from_str_radix(func, 16).ok()?;
    if dev_num > 0x1f || func_num > 0x7 {
        return None;
    }
    Some(raw.to_ascii_lowercase())
}

/// Compute-device hardware class reported by `transcribe-cpp`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComputeDeviceType {
    /// Host CPU.
    Cpu,
    /// Discrete GPU.
    Gpu,
    /// Integrated GPU.
    Igpu,
    /// Non-GPU hardware accelerator.
    Accel,
    /// Unclassified device.
    Unknown,
}

/// Live metadata for one compute device registered with `transcribe-cpp`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComputeDevice {
    /// Device name (for example `"Metal"` or `"Vulkan0"`).
    pub name: String,
    /// Human-readable device description (for example `"Apple M4 Max"`).
    pub description: String,
    /// Lowercase vendor/backend kind (`"cpu"`, `"metal"`, `"vulkan"`, ...).
    pub kind: String,
    /// Device hardware class.
    pub device_type: ComputeDeviceType,
    /// Hardware identifier when reported (PCI BDF for PCI devices).
    pub device_id: Option<String>,
    /// Device UUID when reported (informational only; not a match key).
    pub device_uuid: Option<String>,
    /// Total device memory in bytes, or 0 if unreported.
    pub memory_total: u64,
    /// Available device memory in bytes, or 0 if unreported.
    pub memory_free: u64,
    /// Registry index at enumeration time (display only; not stable across
    /// processes and never used as a match key).
    pub index: Option<usize>,
}

/// Resolves an explicit [`DeviceSelection`] against `devices` by exact backend
/// kind and canonical PCI `device_id`, ignoring indices, names and UUIDs.
///
/// # Errors
///
/// [`PortError`] when `selection.device_id` is malformed, no device matches,
/// or more than one device matches (ambiguous).
pub(crate) fn resolve_device_index(
    selection: &DeviceSelection,
    devices: &[ComputeDevice],
) -> Result<usize, PortError> {
    let wanted_bdf = canonical_pci_bdf(&selection.device_id).ok_or_else(|| {
        PortError(format!(
            "invalid PCI device id {:?}: expected <dddd:bb:dd.f>",
            selection.device_id
        ))
    })?;
    let wanted_backend = selection.backend.as_str();
    let matches: Vec<usize> = devices
        .iter()
        .enumerate()
        .filter(|(_, dev)| {
            dev.kind.eq_ignore_ascii_case(wanted_backend)
                && dev
                    .device_id
                    .as_deref()
                    .and_then(canonical_pci_bdf)
                    .as_deref()
                    == Some(wanted_bdf.as_str())
        })
        .map(|(idx, _)| idx)
        .collect();
    match matches.as_slice() {
        [] => Err(PortError(format!(
            "no live {wanted_backend} compute device matches PCI id {wanted_bdf}"
        ))),
        [only] => Ok(*only),
        many => Err(PortError(format!(
            "ambiguous {wanted_backend} compute device match for PCI id {wanted_bdf} ({} devices)",
            many.len()
        ))),
    }
}

/// Selects the native default device matching `transcribe-cpp`'s `Backend::Auto`
/// order: first discrete GPU, else first integrated GPU, else first CPU.
#[must_use]
pub(crate) fn default_device(devices: &[ComputeDevice]) -> Option<&ComputeDevice> {
    devices
        .iter()
        .find(|d| d.device_type == ComputeDeviceType::Gpu)
        .or_else(|| {
            devices
                .iter()
                .find(|d| d.device_type == ComputeDeviceType::Igpu)
        })
        .or_else(|| {
            devices
                .iter()
                .find(|d| d.device_type == ComputeDeviceType::Cpu)
        })
}

/// Whether `device` is a software rasterizer / CPU Vulkan emulator such as
/// `llvmpipe`, `lavapipe` or `SwiftShader`.
#[must_use]
pub(crate) fn is_software_device(device: &ComputeDevice) -> bool {
    const SOFTWARE_MARKERS: [&str; 5] = [
        "llvmpipe",
        "lavapipe",
        "swiftshader",
        "softpipe",
        "microsoft basic render",
    ];
    let name = device.name.to_ascii_lowercase();
    let desc = device.description.to_ascii_lowercase();
    SOFTWARE_MARKERS
        .iter()
        .any(|marker| name.contains(marker) || desc.contains(marker))
}

/// Qualifies one compute device for automatic speech-model selection policy.
///
/// Only Metal hardware GPUs/iGPUs and Vulkan hardware GPUs/iGPUs (excluding
/// software renderers) qualify for Parakeet on a fresh install; everything else
/// maps to unverified CPU.
#[must_use]
pub(crate) fn qualify_device(device: &ComputeDevice) -> PolicyBackend {
    let is_gpu = matches!(
        device.device_type,
        ComputeDeviceType::Gpu | ComputeDeviceType::Igpu
    );
    if is_gpu && !is_software_device(device) {
        if device.kind.eq_ignore_ascii_case("metal") {
            return PolicyBackend::Metal;
        }
        if device.kind.eq_ignore_ascii_case("vulkan") {
            return PolicyBackend::Vulkan;
        }
    }
    PolicyBackend::Cpu {
        realtime_verified: false,
    }
}

/// Qualifies the selected (or native default) compute device for automatic
/// speech-model selection policy.
///
/// An explicit selection that is missing or ambiguous, or an unresolved native
/// default, fails closed to unverified CPU.
#[must_use]
pub(crate) fn qualify_backend(
    selection: Option<&DeviceSelection>,
    devices: &[ComputeDevice],
) -> PolicyBackend {
    match selection {
        Some(sel) => resolve_device_index(sel, devices)
            .ok()
            .and_then(|idx| devices.get(idx))
            .map_or(
                PolicyBackend::Cpu {
                    realtime_verified: false,
                },
                qualify_device,
            ),
        None => default_device(devices).map_or(
            PolicyBackend::Cpu {
                realtime_verified: false,
            },
            qualify_device,
        ),
    }
}

/// Maps a capability-budgeted [`TranscribeHint`] to native `transcribe-cpp`
/// [`RunOptions`] for `model`.
///
/// - Parakeet: ranked vocabulary terms via `RunOptions::vocabulary`.
/// - Qwen: ranked vocabulary terms plus recent context via `RunOptions::prompt`,
///   with `TimestampKind::None`.
/// - Whisper: initial prompt via `RunExtension::Whisper(WhisperRunOptions)`,
///   never combining `initial_prompt` with `vocabulary` or `prompt`.
#[must_use]
pub(crate) fn run_options_for(
    model: SpeechModel,
    hint: &TranscribeHint,
    language: Option<&str>,
) -> RunOptions {
    build_run_options(model, hint, language, false)
}

/// Like [`run_options_for`], requesting finest available token timestamps on
/// families that support them (Parakeet) for offline detailed extraction.
#[must_use]
pub(crate) fn detailed_run_options_for(
    model: SpeechModel,
    hint: &TranscribeHint,
    language: Option<&str>,
) -> RunOptions {
    build_run_options(model, hint, language, true)
}

fn build_run_options(
    model: SpeechModel,
    hint: &TranscribeHint,
    language: Option<&str>,
    detailed: bool,
) -> RunOptions {
    let base = RunOptions {
        language: language.map(str::to_string),
        ..RunOptions::default()
    };
    match model {
        SpeechModel::ParakeetTdt06bV3 => RunOptions {
            timestamps: if detailed {
                TimestampKind::Token
            } else {
                TimestampKind::Segment
            },
            vocabulary: hint.terms.clone(),
            ..base
        },
        SpeechModel::Qwen3Asr17b => RunOptions {
            timestamps: TimestampKind::None,
            vocabulary: hint.terms.clone(),
            prompt: hint
                .context
                .as_deref()
                .filter(|c| !c.is_empty())
                .map(str::to_string),
            ..base
        },
        SpeechModel::WhisperLargeV3Turbo => {
            let family = hint
                .prompt
                .as_deref()
                .filter(|p| !p.is_empty())
                .map(|prompt| {
                    RunExtension::Whisper(WhisperRunOptions {
                        initial_prompt: Some(prompt.to_string()),
                        ..WhisperRunOptions::default()
                    })
                });
            RunOptions {
                timestamps: TimestampKind::Segment,
                family,
                ..base
            }
        }
    }
}

/// Converts a `transcribe-cpp` timestamp in milliseconds into a 16 kHz sample
/// offset (clamping negative sentinel values to `0`).
#[must_use]
pub(crate) fn ms_to_samples(ms: i64) -> usize {
    usize::try_from(ms.max(0))
        .unwrap_or(usize::MAX)
        .saturating_mul(SAMPLES_PER_MS)
}

/// Preserves Whisper-style leading ASCII spaces on non-empty timed segments
/// after index zero when `transcribe-cpp` trims them, leaving existing leading
/// spaces intact and empty text empty.
#[must_use]
pub(crate) fn format_timed_segment_text(index: usize, text: &str) -> String {
    if text.is_empty() {
        String::new()
    } else if index > 0 && !text.starts_with(' ') {
        format!(" {text}")
    } else {
        text.to_string()
    }
}

/// Converts a native `transcribe-cpp` [`Transcript`] into core's
/// [`Transcription`] according to `model`'s timing capability.
#[must_use]
pub(crate) fn map_transcription(model: SpeechModel, transcript: &Transcript) -> Transcription {
    match model.spec().timing {
        Timing::Timed => Transcription::Timed(
            transcript
                .segments
                .iter()
                .enumerate()
                .map(|(i, seg)| map_phrase(i, seg))
                .collect(),
        ),
        Timing::Untimed => Transcription::Untimed(transcript.text.clone()),
    }
}

fn map_phrase(index: usize, seg: &Segment) -> Phrase {
    Phrase {
        text: format_timed_segment_text(index, &seg.text),
        start: ms_to_samples(seg.t0_ms),
        end: ms_to_samples(seg.t1_ms),
    }
}

/// One token from a detailed decode (used by offline extraction).
#[derive(Debug, Clone, PartialEq)]
pub struct DetailedToken {
    /// Model vocabulary token id.
    pub id: i32,
    /// Decoded token text.
    pub text: String,
    /// Per-token probability when finite and available, otherwise `None`.
    pub p: Option<f32>,
}

/// One timed phrase with its native tokens (used by offline extraction).
#[derive(Debug, Clone, PartialEq)]
pub struct DetailedPhrase {
    /// Phrase text and 16 kHz sample boundaries `[start, end)`.
    pub phrase: Phrase,
    /// Tokens attached to this segment (empty when the family emits none).
    pub tokens: Vec<DetailedToken>,
}

fn map_detailed_token(tok: &Token) -> DetailedToken {
    DetailedToken {
        id: tok.id,
        text: tok.text.clone(),
        p: tok.p.is_finite().then_some(tok.p),
    }
}

fn tokens_for_segment(tokens: &[Token], seg: &Segment) -> Vec<DetailedToken> {
    let range = usize::try_from(seg.first_token)
        .ok()
        .zip(usize::try_from(seg.n_tokens).ok())
        .and_then(|(start, count)| start.checked_add(count).map(|end| start..end));
    range
        .and_then(|r| tokens.get(r))
        .unwrap_or_default()
        .iter()
        .map(map_detailed_token)
        .collect()
}

/// Converts a native `transcribe-cpp` [`Transcript`] into detailed phrases and
/// tokens for offline extraction.
#[must_use]
pub(crate) fn map_detailed_phrases(transcript: &Transcript) -> Vec<DetailedPhrase> {
    transcript
        .segments
        .iter()
        .enumerate()
        .map(|(i, seg)| DetailedPhrase {
            phrase: map_phrase(i, seg),
            tokens: tokens_for_segment(&transcript.tokens, seg),
        })
        .collect()
}

/// Maps Scriber's [`VadSettings`] onto `transcribe-cpp`'s [`VadOptions`].
#[must_use]
pub(crate) fn vad_options_for(settings: &VadSettings) -> VadOptions {
    VadOptions {
        threshold: f64::from(settings.threshold),
        min_speech_ms: settings.min_speech_duration_ms,
        min_silence_ms: settings.min_silence_duration_ms,
        speech_pad_ms: settings.speech_pad_ms,
        ..VadOptions::default()
    }
}

/// Converts `transcribe-cpp` [`VadSegment`] 16 kHz sample intervals
/// `[start_sample, end_sample)` to seconds `(start_s, end_s)`.
///
/// # Errors
///
/// [`PortError`] if a native sample offset is negative or exceeds `u32::MAX`.
pub(crate) fn vad_segments_to_seconds(
    segments: &[VadSegment],
) -> Result<Vec<(f64, f64)>, PortError> {
    let rate = f64::from(RATE);
    segments
        .iter()
        .map(|seg| {
            let start = u32::try_from(seg.start_sample)
                .map_err(|_| PortError(format!("invalid VAD start sample {}", seg.start_sample)))?;
            let end = u32::try_from(seg.end_sample)
                .map_err(|_| PortError(format!("invalid VAD end sample {}", seg.end_sample)))?;
            Ok((f64::from(start) / rate, f64::from(end) / rate))
        })
        .collect()
}

/// Verifies `path` against `expected_bytes` and `expected_sha256` by streaming
/// in fixed-size chunks. Rejects observed non-regular destinations before
/// opening them.
#[must_use]
pub(crate) fn verify_file(
    path: &Path,
    expected_bytes: u64,
    expected_sha256: &str,
) -> ModelInstallState {
    if let Ok(meta) = std::fs::metadata(path)
        && !meta.is_file()
    {
        return ModelInstallState::Invalid;
    }
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return ModelInstallState::Missing,
        Err(_) => return ModelInstallState::Invalid,
    };
    if !file
        .metadata()
        .is_ok_and(|meta| meta.len() == expected_bytes)
    {
        return ModelInstallState::Invalid;
    }
    verify_reader(&mut file, expected_bytes, expected_sha256)
}

fn verify_reader(
    reader: &mut dyn Read,
    expected_bytes: u64,
    expected_sha256: &str,
) -> ModelInstallState {
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; VERIFY_CHUNK_BYTES];
    let mut total: u64 = 0;
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                let chunk = buf.get(..n).unwrap_or(&buf);
                hasher.update(chunk);
                total = total.saturating_add(u64::try_from(chunk.len()).unwrap_or(u64::MAX));
            }
            Err(_) => return ModelInstallState::Invalid,
        }
    }
    let digest = format!("{:x}", hasher.finalize());
    if total == expected_bytes && digest.eq_ignore_ascii_case(expected_sha256) {
        ModelInstallState::Verified
    } else {
        ModelInstallState::Invalid
    }
}

/// Internal trait over a loaded native session so model-free unit tests can
/// exercise every lifecycle path without GGUF assets.
pub(crate) trait LoadedSession: Send {
    fn run(&mut self, samples: &[f32], options: &RunOptions) -> Result<Transcript, PortError>;
    fn backend(&self) -> &str;
}

/// Internal loader seam over `transcribe_cpp::Model::load_with`.
pub(crate) trait NativeLoader: Send + Sync {
    fn load(
        &self,
        path: &Path,
        selection: Option<&DeviceSelection>,
    ) -> Result<Box<dyn LoadedSession>, PortError>;
}

const fn encode_model(model: SpeechModel) -> u8 {
    match model {
        SpeechModel::ParakeetTdt06bV3 => 0,
        SpeechModel::Qwen3Asr17b => 1,
        SpeechModel::WhisperLargeV3Turbo => 2,
    }
}

const fn decode_model(code: u8) -> SpeechModel {
    match code {
        0 => SpeechModel::ParakeetTdt06bV3,
        1 => SpeechModel::Qwen3Asr17b,
        _ => SpeechModel::WhisperLargeV3Turbo,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TargetMode {
    /// Local caller-owned file: presence is checked on disk.
    Local,
    /// Catalog-managed file: presence is tracked via streaming verification.
    Catalog { verified: bool },
}

#[derive(Debug, Clone)]
struct Target {
    model: SpeechModel,
    path: PathBuf,
    mode: TargetMode,
    device: Option<DeviceSelection>,
    generation: u64,
}

struct LoadedEntry {
    generation: u64,
    model: SpeechModel,
    session: Box<dyn LoadedSession>,
}

/// Local `transcribe-cpp` [`Transcriber`] adapter.
///
/// The native model is loaded on demand (or via [`Transcriber::warm`]) and
/// released via [`Transcriber::unload`] or when dropped.
pub struct SpeechRuntime {
    loader: Arc<dyn NativeLoader>,
    /// Spoken language passed to every transcription; `None` lets the model
    /// detect it.
    language: Option<String>,
    target: Mutex<Target>,
    active_model_code: AtomicU8,
    target_gen: AtomicU64,
    loaded_gen: AtomicU64,
    slot: Mutex<Option<LoadedEntry>>,
}

impl fmt::Debug for SpeechRuntime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let target = lock(&self.target);
        f.debug_struct("SpeechRuntime")
            .field("model", &target.model)
            .field("path", &target.path)
            .field("device", &target.device)
            .field("loaded", &self.is_loaded())
            .finish_non_exhaustive()
    }
}

impl SpeechRuntime {
    /// Creates a runtime pointing at a local caller-owned GGUF `path` for
    /// `model` with optional explicit `device`.
    #[must_use]
    pub fn new(model: SpeechModel, path: PathBuf, device: Option<DeviceSelection>) -> Self {
        Self::with_loader(
            Arc::new(native::RealLoader),
            model,
            path,
            TargetMode::Local,
            device,
        )
    }

    /// Creates a catalog-managed runtime pointing at `path` for `model`, where
    /// `verified` records whether the file passed streaming size and SHA-256
    /// verification.
    #[must_use]
    pub(crate) fn new_catalog(
        model: SpeechModel,
        path: PathBuf,
        verified: bool,
        device: Option<DeviceSelection>,
    ) -> Self {
        Self::with_loader(
            Arc::new(native::RealLoader),
            model,
            path,
            TargetMode::Catalog { verified },
            device,
        )
    }

    /// Sets the spoken language that is transcribed, as a short language code
    /// such as `"ja"`. The default is `"en"`.
    ///
    /// The code is not checked here: transcribing returns an error when the
    /// model doesn't support the language.
    #[must_use]
    pub fn with_language(mut self, language: impl Into<String>) -> Self {
        self.language = Some(language.into());
        self
    }

    /// Sends no language with a transcription, so the model detects the spoken
    /// language itself.
    ///
    /// Whichever of [`Self::with_language`] and this method is called last
    /// wins.
    #[must_use]
    pub fn with_detected_language(mut self) -> Self {
        self.language = None;
        self
    }

    #[must_use]
    fn with_loader(
        loader: Arc<dyn NativeLoader>,
        model: SpeechModel,
        path: PathBuf,
        mode: TargetMode,
        device: Option<DeviceSelection>,
    ) -> Self {
        Self {
            loader,
            language: Some("en".to_string()),
            target: Mutex::new(Target {
                model,
                path,
                mode,
                device,
                generation: 1,
            }),
            active_model_code: AtomicU8::new(encode_model(model)),
            target_gen: AtomicU64::new(1),
            loaded_gen: AtomicU64::new(0),
            slot: Mutex::new(None),
        }
    }

    #[must_use]
    pub(crate) fn with_catalog_loader(
        loader: Arc<dyn NativeLoader>,
        model: SpeechModel,
        path: PathBuf,
        verified: bool,
        device: Option<DeviceSelection>,
    ) -> Self {
        Self::with_loader(
            loader,
            model,
            path,
            TargetMode::Catalog { verified },
            device,
        )
    }

    /// Updates the catalog target to `(model, path, verified)` and advances
    /// the target generation so any previously resident context is immediately
    /// no longer reported as current.
    pub(crate) fn retarget_catalog(&self, model: SpeechModel, path: PathBuf, verified: bool) {
        let mut target = lock(&self.target);
        let next_gen = target.generation.wrapping_add(1);
        target.model = model;
        target.path = path;
        target.mode = TargetMode::Catalog { verified };
        target.generation = next_gen;
        self.active_model_code
            .store(encode_model(model), Ordering::Release);
        self.target_gen.store(next_gen, Ordering::Release);
    }

    /// Marks the catalog target verified when `path` still matches the active
    /// destination.
    pub(crate) fn mark_catalog_verified(&self, model: SpeechModel, path: &Path) -> bool {
        let mut target = lock(&self.target);
        if target.model == model && target.path == path {
            target.mode = TargetMode::Catalog { verified: true };
            true
        } else {
            false
        }
    }

    /// Releases a resident context only if it belongs to an older generation
    /// (stale after a folder change).
    pub(crate) fn unload_if_stale(&self) -> bool {
        let current_gen = self.target_gen.load(Ordering::Acquire);
        let mut guard = lock(&self.slot);
        let is_stale = guard
            .as_ref()
            .is_some_and(|entry| entry.generation != current_gen);
        if is_stale {
            let _dropped = guard.take();
            self.loaded_gen.store(0, Ordering::Release);
            true
        } else {
            false
        }
    }

    /// Returns the currently configured target path.
    #[must_use]
    pub(crate) fn target_path(&self) -> PathBuf {
        lock(&self.target).path.clone()
    }

    fn snapshot_target(&self) -> Target {
        lock(&self.target).clone()
    }

    /// Ensures `slot` holds a loaded session matching the current target,
    /// releasing any stale residency before loading the new target.
    fn ensure_loaded<'a>(
        &self,
        guard: &'a mut Option<LoadedEntry>,
    ) -> Result<&'a mut LoadedEntry, PortError> {
        let target = self.snapshot_target();
        // Release any stale context BEFORE loading the replacement so
        // residency never overlaps.
        if guard
            .as_ref()
            .is_some_and(|entry| entry.generation != target.generation)
        {
            let _dropped = guard.take();
            self.loaded_gen.store(0, Ordering::Release);
        }
        if let Some(entry) = guard {
            Ok(entry)
        } else {
            if matches!(target.mode, TargetMode::Catalog { verified: false }) {
                return Err(PortError(format!(
                    "model is not verified at {}",
                    target.path.display()
                )));
            }
            let session = self.loader.load(&target.path, target.device.as_ref())?;
            self.loaded_gen.store(target.generation, Ordering::Release);
            Ok(guard.insert(LoadedEntry {
                generation: target.generation,
                model: target.model,
                session,
            }))
        }
    }

    /// Ensures the model is loaded and returns the native runtime backend name
    /// reported by `transcribe-cpp` (for example `"metal"`, `"vulkan"`, `"cpu"`).
    ///
    /// # Errors
    ///
    /// [`PortError`] if the model cannot be loaded.
    pub fn runtime_backend(&self) -> Result<String, PortError> {
        let mut guard = lock(&self.slot);
        let entry = self.ensure_loaded(&mut guard)?;
        Ok(entry.session.backend().to_string())
    }

    /// Transcribes `samples` (16 kHz mono) and returns timed phrases with
    /// native token detail for offline extraction.
    ///
    /// # Errors
    ///
    /// [`PortError`] if loading or transcription fails.
    pub fn transcribe_detailed(
        &self,
        samples: &[f32],
        hint: &TranscribeHint,
    ) -> Result<Vec<DetailedPhrase>, PortError> {
        let mut guard = lock(&self.slot);
        let entry = self.ensure_loaded(&mut guard)?;
        let options = detailed_run_options_for(entry.model, hint, self.language.as_deref());
        let transcript = entry.session.run(samples, &options)?;
        Ok(map_detailed_phrases(&transcript))
    }
}

impl Transcriber for SpeechRuntime {
    fn active_model(&self) -> SpeechModel {
        decode_model(self.active_model_code.load(Ordering::Acquire))
    }

    fn missing_model(&self) -> Option<String> {
        let target = self.snapshot_target();
        let present = match target.mode {
            TargetMode::Local => target.path.is_file(),
            TargetMode::Catalog { verified } => verified,
        };
        (!present).then(|| target.path.display().to_string())
    }

    fn is_loaded(&self) -> bool {
        let loaded = self.loaded_gen.load(Ordering::Acquire);
        loaded != 0 && loaded == self.target_gen.load(Ordering::Acquire)
    }

    fn warm(&self) -> Result<(), PortError> {
        let mut guard = lock(&self.slot);
        let _entry = self.ensure_loaded(&mut guard)?;
        Ok(())
    }

    fn transcribe(
        &self,
        samples: &[f32],
        hint: &TranscribeHint,
    ) -> Result<Transcription, PortError> {
        let mut guard = lock(&self.slot);
        let entry = self.ensure_loaded(&mut guard)?;
        let options = run_options_for(entry.model, hint, self.language.as_deref());
        let transcript = entry.session.run(samples, &options)?;
        Ok(map_transcription(entry.model, &transcript))
    }

    fn transcribe_loaded(
        &self,
        samples: &[f32],
        hint: &TranscribeHint,
    ) -> Result<Transcription, PortError> {
        let mut guard = lock(&self.slot);
        let Some(entry) = guard.as_mut() else {
            return Err(PortError("The speech model is not loaded.".to_string()));
        };
        let options = run_options_for(entry.model, hint, self.language.as_deref());
        let transcript = entry.session.run(samples, &options)?;
        Ok(map_transcription(entry.model, &transcript))
    }

    fn release(&self) -> bool {
        self.unload()
    }

    fn unload(&self) -> bool {
        let mut guard = lock(&self.slot);
        let released = guard.take().is_some();
        self.loaded_gen.store(0, Ordering::Release);
        released
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

    use super::*;
    use crate::eval::default_vad_settings;
    use transcribe_cpp::Task;

    #[derive(Debug, PartialEq)]
    enum VadCall {
        Load(PathBuf),
        Feed(Vec<f32>),
        Flush,
        Reset,
        Drop,
    }

    type VadCalls = Arc<Mutex<Vec<VadCall>>>;
    type VadScript = std::collections::VecDeque<Result<VadResult, PortError>>;

    struct FakeVadSession {
        calls: VadCalls,
        results: VadScript,
    }

    impl Drop for FakeVadSession {
        fn drop(&mut self) {
            lock(&self.calls).push(VadCall::Drop);
        }
    }

    impl LoadedVadSession for FakeVadSession {
        fn feed(&mut self, samples: &[f32]) -> Result<VadResult, PortError> {
            lock(&self.calls).push(VadCall::Feed(samples.to_vec()));
            self.results.pop_front().unwrap()
        }

        fn flush(&mut self) -> Result<VadResult, PortError> {
            lock(&self.calls).push(VadCall::Flush);
            self.results.pop_front().unwrap()
        }

        fn reset(&mut self) {
            lock(&self.calls).push(VadCall::Reset);
        }
    }

    struct FakeVadLoader {
        calls: VadCalls,
        metadata: (i32, i32),
        results: VadScript,
        error: Option<&'static str>,
    }

    impl NativeVadLoader for FakeVadLoader {
        fn load(
            &self,
            path: &Path,
        ) -> Result<(NativeVadInfo, Box<dyn LoadedVadSession>), PortError> {
            lock(&self.calls).push(VadCall::Load(path.to_path_buf()));
            if let Some(error) = self.error {
                return Err(PortError(error.into()));
            }
            let mut info = NativeVadInfo::default();
            (info.sample_rate, info.frame_samples) = self.metadata;
            let session = FakeVadSession {
                calls: Arc::clone(&self.calls),
                results: self.results.clone(),
            };
            Ok((info, Box::new(session)))
        }
    }

    fn vad_result(first_frame: i64, probs: &[f32]) -> VadResult {
        let mut result = VadResult::default();
        result.first_frame = first_frame;
        result.probs = probs.to_vec();
        result
    }

    #[test]
    fn vad_public_load_returns_native_error_for_missing_model() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing.gguf");
        let error = VadRuntime::load(&path).unwrap_err();
        assert!(error.0.starts_with("could not load VAD model "));
        assert!(error.0.contains(path.to_str().unwrap()));
    }

    #[test]
    fn vad_uses_one_session_and_preserves_frames_and_operation_order() {
        fn assert_send<T: Send>() {}
        assert_send::<VadRuntime>();
        let calls = VadCalls::default();
        let large = i64::from(u32::MAX) + 17;
        let loader = FakeVadLoader {
            calls: Arc::clone(&calls),
            metadata: (16_000, 512),
            results: [
                Ok(vad_result(0, &[0.8, 0.1])),
                Ok(vad_result(large, &[])),
                Ok(vad_result(large, &[0.7, 0.3])),
                Ok(vad_result(0, &[])),
                Ok(vad_result(0, &[0.4])),
            ]
            .into(),
            error: None,
        };
        let path = Path::new("silero.gguf");
        let mut runtime = VadRuntime::load_with(path, &loader).unwrap();
        assert_eq!(
            runtime.info(),
            VadInfo {
                sample_rate: 16_000,
                frame_samples: 512
            }
        );
        assert_eq!(
            format!("{runtime:?}"),
            "VadRuntime { info: VadInfo { sample_rate: 16000, frame_samples: 512 }, .. }"
        );
        let large = u64::try_from(large).unwrap();
        assert_eq!(
            runtime.feed(&[0.1, -0.2]).unwrap(),
            VadFrames {
                probs: vec![0.8, 0.1],
                first_frame: 0
            }
        );
        assert_eq!(
            runtime.feed(&[]).unwrap(),
            VadFrames {
                probs: vec![],
                first_frame: large
            }
        );
        assert_eq!(
            runtime.flush().unwrap(),
            VadFrames {
                probs: vec![0.7, 0.3],
                first_frame: large
            }
        );
        assert_eq!(
            runtime.flush().unwrap(),
            VadFrames {
                probs: vec![],
                first_frame: 0
            }
        );
        runtime.reset();
        assert_eq!(
            runtime.feed(&[0.3]).unwrap(),
            VadFrames {
                probs: vec![0.4],
                first_frame: 0
            }
        );
        let mut expected = vec![
            VadCall::Load(path.into()),
            VadCall::Feed(vec![0.1, -0.2]),
            VadCall::Feed(vec![]),
            VadCall::Flush,
            VadCall::Flush,
            VadCall::Reset,
            VadCall::Feed(vec![0.3]),
        ];
        assert_eq!(*lock(&calls), expected);
        drop(runtime);
        expected.push(VadCall::Drop);
        assert_eq!(*lock(&calls), expected);
    }

    #[test]
    fn vad_accepts_minimum_metadata_and_drops_sessions_with_invalid_metadata() {
        let path = Path::new("vad.gguf");
        for metadata in [(0, 512), (-1, 512), (16_000, 0), (16_000, -1)] {
            let calls = VadCalls::default();
            let loader = FakeVadLoader {
                calls: Arc::clone(&calls),
                metadata,
                results: VadScript::new(),
                error: None,
            };
            assert_eq!(
                VadRuntime::load_with(path, &loader).unwrap_err().0,
                "invalid VAD model metadata"
            );
            assert_eq!(*lock(&calls), [VadCall::Load(path.into()), VadCall::Drop]);
        }
        let loader = FakeVadLoader {
            calls: VadCalls::default(),
            metadata: (1, 1),
            results: VadScript::new(),
            error: None,
        };
        assert_eq!(
            VadRuntime::load_with(path, &loader).unwrap().info(),
            VadInfo {
                sample_rate: 1,
                frame_samples: 1
            }
        );
    }

    #[test]
    fn vad_rejects_negative_indexes_and_propagates_port_errors() {
        let mut loader = FakeVadLoader {
            calls: VadCalls::default(),
            metadata: (16_000, 512),
            results: [
                Ok(vad_result(-1, &[])),
                Ok(vad_result(-1, &[])),
                Err(PortError("feed failed".into())),
                Err(PortError("flush failed".into())),
            ]
            .into(),
            error: Some("load failed"),
        };
        let path = Path::new("vad.gguf");
        assert_eq!(
            VadRuntime::load_with(path, &loader).unwrap_err().0,
            "load failed"
        );
        loader.error = None;
        let mut runtime = VadRuntime::load_with(path, &loader).unwrap();
        assert_eq!(
            runtime.feed(&[]).unwrap_err().0,
            "invalid VAD first frame index"
        );
        assert_eq!(
            runtime.flush().unwrap_err().0,
            "invalid VAD first frame index"
        );
        assert_eq!(runtime.feed(&[]).unwrap_err().0, "feed failed");
        assert_eq!(runtime.flush().unwrap_err().0, "flush failed");
    }

    #[test]
    fn verify_artifact_checks_pinned_size_and_digest() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("model.gguf");
        let source = Source {
            url: "unused".into(),
            bytes: 4,
            sha256: format!("{:x}", Sha256::digest(b"vad!")),
        };
        assert_eq!(verify_artifact(&path, &source), ModelInstallState::Missing);
        assert_eq!(
            verify_artifact(dir.path(), &source),
            ModelInstallState::Invalid
        );
        for (bytes, expected) in [
            (b"vad!".as_slice(), ModelInstallState::Verified),
            (b"vad", ModelInstallState::Invalid),
            (b"vad?", ModelInstallState::Invalid),
        ] {
            std::fs::write(&path, bytes).unwrap();
            assert_eq!(verify_artifact(&path, &source), expected);
        }
    }

    fn device(
        name: &str,
        description: &str,
        kind: &str,
        device_type: ComputeDeviceType,
        device_id: Option<&str>,
    ) -> ComputeDevice {
        ComputeDevice {
            name: name.to_string(),
            description: description.to_string(),
            kind: kind.to_string(),
            device_type,
            device_id: device_id.map(str::to_string),
            device_uuid: Some("11111111-2222-3333-4444-555555555555".to_string()),
            memory_total: 8_000_000_000,
            memory_free: 4_000_000_000,
            index: Some(0),
        }
    }

    #[test]
    fn device_selection_parses_normalizes_and_rejects_invalid_inputs() {
        let metal = DeviceSelection::parse("metal@0000:0A:1F.7").unwrap();
        assert_eq!(
            metal,
            DeviceSelection {
                backend: DeviceBackend::Metal,
                device_id: "0000:0a:1f.7".to_string(),
            },
            "Metal PCI BDF normalized to lowercase"
        );
        assert_eq!(metal.to_string(), "metal@0000:0a:1f.7", "Display format");
        assert_eq!(
            metal.backend.to_transcribe_backend(),
            NativeBackend::Metal,
            "Metal maps to transcribe_cpp::Backend::Metal"
        );

        let vulkan: DeviceSelection = "vulkan@FFFF:00:00.0".parse().unwrap();
        assert_eq!(
            vulkan,
            DeviceSelection {
                backend: DeviceBackend::Vulkan,
                device_id: "ffff:00:00.0".to_string(),
            },
            "Vulkan FromStr parses and lowercases"
        );
        assert_eq!(
            vulkan.backend.to_transcribe_backend(),
            NativeBackend::Vulkan,
            "Vulkan maps to transcribe_cpp::Backend::Vulkan"
        );

        for bad in [
            "",
            "0",
            "1",
            "vulkan",
            "cuda@0000:01:00.0",
            "METAL@0000:01:00.0",
            "vulkan@0000:01:00",
            "vulkan@0000:01:00.00",
            "vulkan@000:01:00.0",
            "vulkan@0000-01:00.0",
            "vulkan@0000:01-00.0",
            "vulkan@0000:01:00:0",
            "vulkan@0000:01:20.0", // device 0x20 > 0x1f
            "vulkan@0000:01:00.8", // function 8 > 7
            "vulkan@000g:01:00.0",
            "vulkan@0000:0g:00.0",
            "vulkan@0000:01:0g.0",
            "vulkan@0000:01:00.g",
        ] {
            assert!(
                DeviceSelection::parse(bad).is_err(),
                "{bad:?} must be rejected"
            );
        }
    }

    #[test]
    fn device_resolution_matches_unique_backend_and_pci_ignoring_index_name_and_uuid() {
        let devices = vec![
            ComputeDevice {
                index: Some(99),
                device_uuid: Some("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa".to_string()),
                ..device(
                    "CPU",
                    "Host CPU",
                    "cpu",
                    ComputeDeviceType::Cpu,
                    Some("0000:01:00.0"),
                )
            },
            ComputeDevice {
                index: Some(0),
                device_uuid: Some("bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb".to_string()),
                ..device(
                    "Vulkan0",
                    "AMD Radeon RX 7900",
                    "vulkan",
                    ComputeDeviceType::Gpu,
                    Some("0000:01:00.0"),
                )
            },
            ComputeDevice {
                index: Some(1),
                device_uuid: Some("bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb".to_string()),
                ..device(
                    "Vulkan1",
                    "Intel Arc",
                    "vulkan",
                    ComputeDeviceType::Igpu,
                    Some("0000:02:00.0"),
                )
            },
        ];

        // Uppercase selector struct literal still canonicalizes and resolves uniquely.
        let sel = DeviceSelection {
            backend: DeviceBackend::Vulkan,
            device_id: "0000:02:00.0".to_string(),
        };
        assert_eq!(
            resolve_device_index(&sel, &devices),
            Ok(2),
            "matches Vulkan index 2 by PCI id even though UUID duplicates index 1"
        );

        // Missing backend/PCI fails closed.
        let missing = DeviceSelection::parse("metal@0000:01:00.0").unwrap();
        let err = resolve_device_index(&missing, &devices).unwrap_err();
        assert!(
            err.to_string().contains("no live metal compute device"),
            "missing device error: {err}"
        );

        // Malformed struct literal fails closed.
        let bad = DeviceSelection {
            backend: DeviceBackend::Vulkan,
            device_id: "not-a-bdf".to_string(),
        };
        assert!(
            resolve_device_index(&bad, &devices).is_err(),
            "malformed struct literal fails closed"
        );

        // Duplicate matching PCI entries fail closed as ambiguous.
        let dup = vec![
            device(
                "Vulkan0",
                "Card A",
                "vulkan",
                ComputeDeviceType::Gpu,
                Some("0000:01:00.0"),
            ),
            device(
                "Vulkan1",
                "Card B",
                "vulkan",
                ComputeDeviceType::Gpu,
                Some("0000:01:00.0"),
            ),
        ];
        let amb = DeviceSelection::parse("vulkan@0000:01:00.0").unwrap();
        let amb_err = resolve_device_index(&amb, &dup).unwrap_err();
        assert!(
            amb_err.to_string().contains("ambiguous vulkan"),
            "ambiguous match fails closed: {amb_err}"
        );
    }

    #[test]
    fn qualify_device_excludes_software_devices_and_cpu() {
        let cpu = device("CPU", "x86_64", "cpu", ComputeDeviceType::Cpu, None);
        let discrete_metal = device(
            "Metal",
            "Apple M4 Max",
            "metal",
            ComputeDeviceType::Gpu,
            None,
        );
        let integrated_metal = device("Metal", "Apple M1", "metal", ComputeDeviceType::Igpu, None);
        let discrete_vulkan = device(
            "Vulkan0",
            "AMD Radeon",
            "vulkan",
            ComputeDeviceType::Gpu,
            Some("0000:01:00.0"),
        );
        let integrated_vulkan = device(
            "Vulkan1",
            "Intel UHD",
            "vulkan",
            ComputeDeviceType::Igpu,
            Some("0000:00:02.0"),
        );
        let llvmpipe = device(
            "Vulkan0",
            "llvmpipe (LLVM 18.1.3)",
            "vulkan",
            ComputeDeviceType::Gpu,
            Some("0000:00:00.0"),
        );
        let lavapipe = device(
            "lavapipe",
            "Mesa Vulkan",
            "vulkan",
            ComputeDeviceType::Gpu,
            None,
        );
        let swiftshader = device(
            "Vulkan0",
            "SwiftShader Device",
            "vulkan",
            ComputeDeviceType::Igpu,
            None,
        );
        let accel = device("NPU", "Accel", "vulkan", ComputeDeviceType::Accel, None);
        let cuda_gpu = device("CUDA0", "NVIDIA", "cuda", ComputeDeviceType::Gpu, None);

        assert_eq!(
            qualify_device(&discrete_metal),
            PolicyBackend::Metal,
            "Metal GPU"
        );
        assert_eq!(
            qualify_device(&integrated_metal),
            PolicyBackend::Metal,
            "Metal iGPU"
        );
        assert_eq!(
            qualify_device(&discrete_vulkan),
            PolicyBackend::Vulkan,
            "Vulkan GPU"
        );
        assert_eq!(
            qualify_device(&integrated_vulkan),
            PolicyBackend::Vulkan,
            "Vulkan iGPU"
        );
        let unverified = PolicyBackend::Cpu {
            realtime_verified: false,
        };
        for non_qualifying in [&cpu, &llvmpipe, &lavapipe, &swiftshader, &accel, &cuda_gpu] {
            assert_eq!(
                qualify_device(non_qualifying),
                unverified,
                "{:?} must not qualify as hardware GPU",
                non_qualifying.description
            );
        }
    }

    #[test]
    fn backend_qualification_evaluates_only_selected_or_native_default() {
        let cpu = device("CPU", "x86_64", "cpu", ComputeDeviceType::Cpu, None);
        let discrete_vulkan = device(
            "Vulkan0",
            "AMD Radeon",
            "vulkan",
            ComputeDeviceType::Gpu,
            Some("0000:01:00.0"),
        );
        let integrated_vulkan = device(
            "Vulkan1",
            "Intel UHD",
            "vulkan",
            ComputeDeviceType::Igpu,
            Some("0000:00:02.0"),
        );
        let llvmpipe = device(
            "Vulkan0",
            "llvmpipe (LLVM 18.1.3)",
            "vulkan",
            ComputeDeviceType::Gpu,
            Some("0000:00:00.0"),
        );
        let accel = device("NPU", "Accel", "vulkan", ComputeDeviceType::Accel, None);
        let unverified = PolicyBackend::Cpu {
            realtime_verified: false,
        };

        assert_eq!(qualify_backend(None, &[]), unverified, "empty registry");
        assert_eq!(
            default_device(std::slice::from_ref(&accel)),
            None,
            "accel alone has no native default device"
        );
        assert_eq!(
            default_device(&[accel.clone(), cpu.clone()]),
            Some(&cpu),
            "default_device selects CPU past non-CPU accel"
        );
        assert_eq!(
            qualify_backend(None, std::slice::from_ref(&accel)),
            unverified,
            "unresolved default"
        );
        assert_eq!(
            qualify_backend(
                None,
                &[llvmpipe.clone(), integrated_vulkan.clone(), cpu.clone()]
            ),
            unverified,
            "non-qualifying default GPU (llvmpipe) is not skipped for later iGPU"
        );
        assert_eq!(
            qualify_backend(None, &[cpu.clone(), integrated_vulkan]),
            PolicyBackend::Vulkan,
            "first iGPU qualifies when no discrete GPU is present"
        );
        assert_eq!(
            qualify_backend(None, std::slice::from_ref(&cpu)),
            unverified,
            "CPU default is unverified CPU"
        );

        let sel_gpu = DeviceSelection::parse("vulkan@0000:01:00.0").unwrap();
        assert_eq!(
            qualify_backend(Some(&sel_gpu), &[llvmpipe, discrete_vulkan.clone()]),
            PolicyBackend::Vulkan,
            "explicit hardware Vulkan GPU qualifies even when llvmpipe is first"
        );
        let sel_missing = DeviceSelection::parse("vulkan@0000:09:00.0").unwrap();
        assert_eq!(
            qualify_backend(Some(&sel_missing), &[discrete_vulkan]),
            unverified,
            "missing explicit selection fails closed to unverified CPU"
        );
        let live = compute_devices();
        assert!(
            !live.is_empty(),
            "transcribe-cpp registers at least one compute device (CPU)"
        );
    }

    #[test]
    fn transcribe_hint_maps_to_exact_native_run_options_per_model() {
        let full_hint = TranscribeHint {
            terms: vec!["Vortac".to_string(), "Scriber".to_string()],
            prompt: Some("Glossary: Vortac, Scriber.".to_string()),
            context: Some("Recent conversation about Vortac.".to_string()),
        };

        // Parakeet: ranked vocabulary only, Segment timestamps (Token for detailed).
        let parakeet = run_options_for(SpeechModel::ParakeetTdt06bV3, &full_hint, Some("en"));
        assert_eq!(parakeet.task, Task::Transcribe, "Parakeet task");
        assert_eq!(
            parakeet.language.as_deref(),
            Some("en"),
            "Parakeet language"
        );
        assert_eq!(
            parakeet.timestamps,
            TimestampKind::Segment,
            "Parakeet regular timestamps"
        );
        assert_eq!(
            parakeet.vocabulary, full_hint.terms,
            "Parakeet receives ranked vocabulary"
        );
        assert_eq!(parakeet.prompt, None, "Parakeet receives no prompt");
        assert_eq!(parakeet.family, None, "Parakeet receives no family ext");

        let parakeet_detailed =
            detailed_run_options_for(SpeechModel::ParakeetTdt06bV3, &full_hint, Some("en"));
        assert_eq!(
            parakeet_detailed.timestamps,
            TimestampKind::Token,
            "Parakeet detailed requests Token timestamps"
        );

        // Qwen: vocabulary + context via RunOptions::prompt, TimestampKind::None.
        let qwen = run_options_for(SpeechModel::Qwen3Asr17b, &full_hint, Some("en"));
        assert_eq!(qwen.task, Task::Transcribe, "Qwen task");
        assert_eq!(qwen.language.as_deref(), Some("en"), "Qwen language");
        assert_eq!(qwen.timestamps, TimestampKind::None, "Qwen is untimed");
        assert_eq!(
            qwen.vocabulary, full_hint.terms,
            "Qwen receives ranked vocabulary"
        );
        assert_eq!(
            qwen.prompt.as_deref(),
            Some("Recent conversation about Vortac."),
            "Qwen receives recent context via RunOptions::prompt"
        );
        assert_eq!(qwen.family, None, "Qwen receives no family ext");

        // Qwen omits empty context.
        let qwen_empty = run_options_for(
            SpeechModel::Qwen3Asr17b,
            &TranscribeHint {
                terms: vec![],
                prompt: None,
                context: Some(String::new()),
            },
            Some("en"),
        );
        assert_eq!(qwen_empty.prompt, None, "empty Qwen context maps to None");

        // Whisper: initial_prompt via WhisperRunOptions only, never vocabulary/prompt.
        let whisper = run_options_for(SpeechModel::WhisperLargeV3Turbo, &full_hint, Some("en"));
        assert_eq!(whisper.task, Task::Transcribe, "Whisper task");
        assert_eq!(whisper.language.as_deref(), Some("en"), "Whisper language");
        assert_eq!(
            whisper.timestamps,
            TimestampKind::Segment,
            "Whisper uses Segment timestamps"
        );
        assert!(
            whisper.vocabulary.is_empty(),
            "Whisper never combines vocabulary with initial_prompt"
        );
        assert_eq!(
            whisper.prompt, None,
            "Whisper never combines RunOptions::prompt with initial_prompt"
        );
        assert_eq!(
            whisper.family,
            Some(RunExtension::Whisper(WhisperRunOptions {
                initial_prompt: Some("Glossary: Vortac, Scriber.".to_string()),
                ..WhisperRunOptions::default()
            })),
            "Whisper maps prompt into WhisperRunOptions::initial_prompt"
        );
        assert_eq!(
            detailed_run_options_for(SpeechModel::WhisperLargeV3Turbo, &full_hint, Some("en"))
                .timestamps,
            TimestampKind::Segment,
            "Whisper detailed keeps Segment timestamps (Word/Token rejected by Whisper)"
        );

        // Whisper omits empty prompt.
        let whisper_empty = run_options_for(
            SpeechModel::WhisperLargeV3Turbo,
            &TranscribeHint {
                terms: vec!["ignored".to_string()],
                prompt: Some(String::new()),
                context: Some("ignored".to_string()),
            },
            Some("en"),
        );
        assert_eq!(
            whisper_empty.family, None,
            "empty Whisper prompt emits no WhisperRunOptions extension"
        );
    }

    #[test]
    fn run_options_carry_the_language_and_nothing_else_changes_with_it() {
        let hint = TranscribeHint {
            terms: vec!["Vortac".to_string()],
            prompt: Some("Glossary: Vortac.".to_string()),
            context: Some("Recent conversation.".to_string()),
        };
        for model in [
            SpeechModel::ParakeetTdt06bV3,
            SpeechModel::Qwen3Asr17b,
            SpeechModel::WhisperLargeV3Turbo,
        ] {
            for options_for in [run_options_for, detailed_run_options_for] {
                let english = options_for(model, &hint, Some("en"));
                let japanese = options_for(model, &hint, Some("ja"));
                assert_eq!(japanese.language.as_deref(), Some("ja"), "{model:?}");
                assert_eq!(
                    japanese,
                    RunOptions {
                        language: Some("ja".to_string()),
                        ..english.clone()
                    },
                    "{model:?}: only the language differs"
                );
                assert_eq!(
                    options_for(model, &hint, None),
                    RunOptions {
                        language: None,
                        ..english
                    },
                    "{model:?}: no language, otherwise as English"
                );
            }
        }
    }

    fn sample_transcript() -> Transcript {
        Transcript {
            text: "Hello. World. Already spaced.".to_string(),
            segments: vec![
                Segment {
                    t0_ms: 0,
                    t1_ms: 1_000,
                    first_token: 0,
                    n_tokens: 2,
                    text: "Hello.".to_string(),
                    ..Segment::default()
                },
                Segment {
                    t0_ms: 1_000,
                    t1_ms: 1_500,
                    first_token: 2,
                    n_tokens: 0,
                    text: String::new(),
                    ..Segment::default()
                },
                Segment {
                    t0_ms: 1_500,
                    t1_ms: 2_250,
                    first_token: 2,
                    n_tokens: 1,
                    text: "World.".to_string(),
                    ..Segment::default()
                },
                Segment {
                    t0_ms: 2_250,
                    t1_ms: 3_000,
                    first_token: -1,
                    n_tokens: 1,
                    text: " Already spaced.".to_string(),
                    ..Segment::default()
                },
            ],
            tokens: vec![
                Token {
                    id: 10,
                    p: 0.9,
                    text: "Hello".to_string(),
                    ..Token::default()
                },
                Token {
                    id: 11,
                    p: f32::NAN,
                    text: ".".to_string(),
                    ..Token::default()
                },
                Token {
                    id: 12,
                    p: f32::INFINITY,
                    text: "World.".to_string(),
                    ..Token::default()
                },
            ],
            ..Transcript::default()
        }
    }

    #[test]
    fn transcription_mapping_converts_ms_boundaries_spaces_and_untimed_text() {
        assert_eq!(ms_to_samples(0), 0, "0 ms = 0 samples");
        assert_eq!(ms_to_samples(1_000), 16_000, "1000 ms = 16000 samples");
        assert_eq!(ms_to_samples(1_250), 20_000, "1250 ms = 20000 samples");
        assert_eq!(ms_to_samples(-50), 0, "negative ms clamps to 0");

        let transcript = sample_transcript();
        let expected_phrases = vec![
            Phrase {
                text: "Hello.".to_string(),
                start: 0,
                end: 16_000,
            },
            Phrase {
                text: String::new(),
                start: 16_000,
                end: 24_000,
            },
            Phrase {
                text: " World.".to_string(),
                start: 24_000,
                end: 36_000,
            },
            Phrase {
                text: " Already spaced.".to_string(),
                start: 36_000,
                end: 48_000,
            },
        ];
        for timed_model in [
            SpeechModel::WhisperLargeV3Turbo,
            SpeechModel::ParakeetTdt06bV3,
        ] {
            assert_eq!(
                map_transcription(timed_model, &transcript),
                Transcription::Timed(expected_phrases.clone()),
                "{timed_model}: timed phrases with exact 16 kHz boundaries and space handling"
            );
        }
        let lead_space = Transcript {
            segments: vec![Segment {
                t0_ms: 100,
                t1_ms: 200,
                text: " Hello.".to_string(),
                ..Segment::default()
            }],
            ..Transcript::default()
        };
        assert_eq!(
            map_transcription(SpeechModel::WhisperLargeV3Turbo, &lead_space),
            Transcription::Timed(vec![Phrase {
                text: " Hello.".to_string(),
                start: 1_600,
                end: 3_200,
            }]),
            "index 0 preserves existing leading space"
        );
        assert_eq!(
            map_transcription(SpeechModel::Qwen3Asr17b, &transcript),
            Transcription::Untimed("Hello. World. Already spaced.".to_string()),
            "Qwen returns untimed text with no artificial spans"
        );
    }

    #[test]
    fn detailed_mapping_converts_tokens_and_non_finite_probabilities() {
        let detailed = map_detailed_phrases(&sample_transcript());
        assert_eq!(detailed.len(), 4, "four detailed phrases");
        assert_eq!(
            detailed[0].tokens,
            vec![
                DetailedToken {
                    id: 10,
                    text: "Hello".to_string(),
                    p: Some(0.9)
                },
                DetailedToken {
                    id: 11,
                    text: ".".to_string(),
                    p: None
                },
            ],
            "segment 0 maps finite p and NaN -> None"
        );
        assert!(detailed[1].tokens.is_empty(), "segment 1 has zero tokens");
        assert_eq!(
            detailed[2].tokens,
            vec![DetailedToken {
                id: 12,
                text: "World.".to_string(),
                p: None
            }],
            "infinite p maps to None"
        );
        assert!(
            detailed[3].tokens.is_empty(),
            "negative first_token safely maps to empty tokens"
        );
    }

    #[test]
    fn vad_options_and_span_units_map_eval_and_extract_settings_exactly() {
        let eval_defaults = default_vad_settings();
        let eval_opts = vad_options_for(&eval_defaults);
        assert_eq!(eval_opts.threshold, 0.5, "eval default threshold");
        assert_eq!(eval_opts.min_silence_ms, 100, "eval default silence ms");
        assert_eq!(eval_opts.min_speech_ms, 250, "eval default speech ms");
        assert_eq!(eval_opts.speech_pad_ms, 30, "eval default pad ms");
        assert_eq!(
            eval_opts.neg_threshold,
            VadOptions::default().neg_threshold,
            "neg_threshold preserved from native defaults"
        );
        assert_eq!(
            eval_opts.max_speech_ms,
            VadOptions::default().max_speech_ms,
            "max_speech_ms preserved from native defaults"
        );

        let extract_custom = VadSettings {
            name: "tight".to_string(),
            threshold: 0.25,
            min_silence_duration_ms: 400,
            speech_pad_ms: 75,
            min_speech_duration_ms: 150,
        };
        let custom_opts = vad_options_for(&extract_custom);
        assert_eq!(custom_opts.threshold, 0.25, "extract custom threshold");
        assert_eq!(custom_opts.min_silence_ms, 400, "extract custom silence ms");
        assert_eq!(custom_opts.min_speech_ms, 150, "extract custom speech ms");
        assert_eq!(custom_opts.speech_pad_ms, 75, "extract custom pad ms");

        let vad_seg = |start_sample: i64, end_sample: i64| {
            let mut seg = VadSegment::default();
            seg.start_sample = start_sample;
            seg.end_sample = end_sample;
            seg
        };
        let segs = vec![vad_seg(0, 8_000), vad_seg(16_000, 40_000)];
        assert_eq!(
            vad_segments_to_seconds(&segs),
            Ok(vec![(0.0, 0.5), (1.0, 2.5)]),
            "16 kHz samples convert exactly to seconds"
        );
        assert_eq!(
            vad_segments_to_seconds(&[]),
            Ok(vec![]),
            "empty VAD segments stay empty"
        );
        assert!(
            vad_segments_to_seconds(&[vad_seg(-1, 16_000)]).is_err(),
            "negative start_sample fails closed"
        );
        assert!(
            vad_segments_to_seconds(&[vad_seg(0, -1)]).is_err(),
            "negative end_sample fails closed"
        );
    }

    #[test]
    fn verify_file_and_reader_distinguish_missing_invalid_and_verified() {
        let dir = tempfile::tempdir().unwrap();
        let body = b"synthetic-gguf-payload";
        let bytes = u64::try_from(body.len()).unwrap();
        let sha = format!("{:x}", Sha256::digest(body));

        let missing = dir.path().join("missing.gguf");
        assert_eq!(
            verify_file(&missing, bytes, &sha),
            ModelInstallState::Missing,
            "absent file is Missing"
        );

        let subdir = dir.path().join("subdir");
        std::fs::create_dir(&subdir).unwrap();
        assert_eq!(
            verify_file(&subdir, bytes, &sha),
            ModelInstallState::Invalid,
            "directory at target path is Invalid"
        );
        let dir_len = std::fs::metadata(&subdir).unwrap().len();
        assert_eq!(
            verify_file(&subdir, dir_len, &sha),
            ModelInstallState::Invalid,
            "directory matching expected byte length is still Invalid"
        );

        #[cfg(unix)]
        {
            let empty_sha = format!("{:x}", Sha256::digest(b""));
            assert_eq!(
                verify_file(Path::new("/dev/null"), 0, &empty_sha),
                ModelInstallState::Invalid,
                "character device matching empty length and digest is Invalid before open"
            );
            let fifo = dir.path().join("non-regular.gguf");
            assert!(
                std::process::Command::new("mkfifo")
                    .arg(&fifo)
                    .status()
                    .unwrap()
                    .success(),
                "mkfifo created non-regular fixture"
            );
            assert_eq!(
                verify_file(&fifo, bytes, &sha),
                ModelInstallState::Invalid,
                "FIFO is rejected as Invalid without blocking on open"
            );
        }

        let wrong_len = dir.path().join("short.gguf");
        std::fs::write(&wrong_len, b"short").unwrap();
        assert_eq!(
            verify_file(&wrong_len, bytes, &sha),
            ModelInstallState::Invalid,
            "wrong length is Invalid"
        );

        let wrong_sha = dir.path().join("corrupt.gguf");
        std::fs::write(&wrong_sha, vec![b'X'; body.len()]).unwrap();
        assert_eq!(
            verify_file(&wrong_sha, bytes, &sha),
            ModelInstallState::Invalid,
            "same length with wrong digest is Invalid"
        );

        let good = dir.path().join("good.gguf");
        std::fs::write(&good, body).unwrap();
        assert_eq!(
            verify_file(&good, bytes, &sha.to_ascii_uppercase()),
            ModelInstallState::Verified,
            "matching size and case-insensitive SHA-256 is Verified"
        );
        assert_eq!(
            verify_file(&good.join("not-a-dir"), bytes, &sha),
            ModelInstallState::Invalid,
            "non-NotFound open error (ENOTDIR) is Invalid"
        );

        assert_eq!(
            verify_reader(&mut FailingReader, bytes, &sha),
            ModelInstallState::Invalid,
            "mid-stream read error is Invalid"
        );
    }

    struct FailingReader;
    impl Read for FailingReader {
        fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("io failure"))
        }
    }

    struct FakeSession {
        backend: String,
        transcript: Transcript,
        run_error: Option<String>,
        last_options: Arc<Mutex<Option<RunOptions>>>,
        drops: Arc<AtomicUsize>,
    }

    impl Drop for FakeSession {
        fn drop(&mut self) {
            let _prev = self.drops.fetch_add(1, AtomicOrdering::SeqCst);
        }
    }

    impl LoadedSession for FakeSession {
        fn run(&mut self, _samples: &[f32], options: &RunOptions) -> Result<Transcript, PortError> {
            *lock(&self.last_options) = Some(options.clone());
            match &self.run_error {
                Some(message) => Err(PortError(message.clone())),
                None => Ok(self.transcript.clone()),
            }
        }

        fn backend(&self) -> &str {
            &self.backend
        }
    }

    struct FakeLoader {
        loads: AtomicUsize,
        drops: Arc<AtomicUsize>,
        last_options: Arc<Mutex<Option<RunOptions>>>,
        transcript: Transcript,
        run_error: Option<String>,
    }

    impl FakeLoader {
        fn new(transcript: Transcript) -> Self {
            Self {
                loads: AtomicUsize::new(0),
                drops: Arc::new(AtomicUsize::new(0)),
                last_options: Arc::new(Mutex::new(None)),
                transcript,
                run_error: None,
            }
        }
    }

    impl NativeLoader for FakeLoader {
        fn load(
            &self,
            _path: &Path,
            _selection: Option<&DeviceSelection>,
        ) -> Result<Box<dyn LoadedSession>, PortError> {
            let _prev = self.loads.fetch_add(1, AtomicOrdering::SeqCst);
            Ok(Box::new(FakeSession {
                backend: "metal".to_string(),
                transcript: self.transcript.clone(),
                run_error: self.run_error.clone(),
                last_options: Arc::clone(&self.last_options),
                drops: Arc::clone(&self.drops),
            }))
        }
    }

    fn fake_catalog_runtime(
        dir: &tempfile::TempDir,
    ) -> (Arc<FakeLoader>, SpeechRuntime, PathBuf, PathBuf) {
        let transcript = Transcript {
            text: "Hello world.".to_string(),
            segments: vec![Segment {
                t0_ms: 0,
                t1_ms: 500,
                first_token: 0,
                n_tokens: 1,
                text: "Hello world.".to_string(),
                ..Segment::default()
            }],
            tokens: vec![Token {
                id: 7,
                p: 0.75,
                text: "Hello".to_string(),
                ..Token::default()
            }],
            ..Transcript::default()
        };
        let loader = Arc::new(FakeLoader::new(transcript));
        let loader_clone = Arc::clone(&loader);
        let dyn_loader: Arc<dyn NativeLoader> = loader_clone;
        let path_a = dir.path().join("a.gguf");
        let path_b = dir.path().join("b.gguf");
        let rt = SpeechRuntime::with_catalog_loader(
            dyn_loader,
            SpeechModel::ParakeetTdt06bV3,
            path_a.clone(),
            false,
            None,
        );
        (loader, rt, path_a, path_b)
    }

    #[test]
    fn speech_runtime_local_and_catalog_warm_transcribe() {
        let dir = tempfile::tempdir().unwrap();
        let local_path = dir.path().join("local.gguf");
        let local_rt =
            SpeechRuntime::new(SpeechModel::WhisperLargeV3Turbo, local_path.clone(), None);
        assert_eq!(
            local_rt.missing_model().as_deref(),
            Some(local_path.to_string_lossy().as_ref()),
            "missing local file reports path"
        );
        std::fs::write(&local_path, b"local").unwrap();
        assert_eq!(
            local_rt.missing_model(),
            None,
            "existing local file is present"
        );
        assert!(
            format!("{local_rt:?}").contains("SpeechRuntime"),
            "Debug impl"
        );

        let (loader, rt, path_a, path_b) = fake_catalog_runtime(&dir);
        assert_eq!(
            rt.active_model(),
            SpeechModel::ParakeetTdt06bV3,
            "active model"
        );
        assert_eq!(rt.target_path(), path_a, "target_path");
        assert!(!rt.is_loaded(), "cold at creation");
        assert!(
            rt.missing_model().is_some(),
            "unverified catalog target reports missing"
        );
        assert!(rt.warm().is_err(), "unverified catalog target refuses warm");
        assert!(
            rt.transcribe_loaded(&[0.0; 160], &TranscribeHint::default())
                .is_err(),
            "transcribe_loaded refuses when unloaded"
        );
        assert!(!rt.unload(), "unload when cold returns false");
        assert!(
            !rt.unload_if_stale(),
            "unload_if_stale when cold returns false"
        );
        assert!(
            !rt.mark_catalog_verified(SpeechModel::ParakeetTdt06bV3, &path_b),
            "wrong path"
        );
        assert!(
            rt.mark_catalog_verified(SpeechModel::ParakeetTdt06bV3, &path_a),
            "current path"
        );
        assert_eq!(rt.missing_model(), None, "verified catalog path is ready");

        rt.warm().unwrap();
        assert!(rt.is_loaded(), "loaded after warm");
        rt.warm().unwrap();
        assert_eq!(
            loader.loads.load(AtomicOrdering::SeqCst),
            1,
            "second warm is a no-op"
        );
        assert_eq!(
            rt.runtime_backend().unwrap(),
            "metal",
            "runtime_backend reports backend"
        );
        assert!(!rt.unload_if_stale(), "current context is not stale");

        let hint = TranscribeHint {
            terms: vec!["Vortac".to_string()],
            prompt: None,
            context: None,
        };
        assert_eq!(
            rt.transcribe(&[0.0; 160], &hint).unwrap(),
            Transcription::Timed(vec![Phrase {
                text: "Hello world.".to_string(),
                start: 0,
                end: 8_000,
            }]),
            "transcribe maps timed output"
        );
        let detailed = rt.transcribe_detailed(&[0.0; 160], &hint).unwrap();
        assert_eq!(detailed.len(), 1, "transcribe_detailed returns phrases");
        assert_eq!(detailed[0].tokens[0].id, 7, "detailed token preserved");
    }

    #[test]
    fn speech_runtime_retarget_stale_unload_and_release() {
        let dir = tempfile::tempdir().unwrap();
        let (loader, rt, path_a, path_b) = fake_catalog_runtime(&dir);
        let _verified = rt.mark_catalog_verified(SpeechModel::ParakeetTdt06bV3, &path_a);
        rt.warm().unwrap();
        let hint = TranscribeHint::default();

        // Retargeting while resident marks is_loaded() false while in-flight drain can finish.
        rt.retarget_catalog(SpeechModel::Qwen3Asr17b, path_b.clone(), true);
        assert_eq!(rt.active_model(), SpeechModel::Qwen3Asr17b, "updated model");
        assert!(
            !rt.is_loaded(),
            "old-generation context is no longer reported as current"
        );
        assert_eq!(
            rt.transcribe_loaded(&[0.0; 160], &hint).unwrap(),
            Transcription::Timed(vec![Phrase {
                text: "Hello world.".to_string(),
                start: 0,
                end: 8_000,
            }]),
            "in-flight transcribe_loaded uses the retained old Parakeet context"
        );

        // Explicit warm drops old context BEFORE loading the new one.
        rt.warm().unwrap();
        assert_eq!(
            loader.drops.load(AtomicOrdering::SeqCst),
            1,
            "stale dropped first"
        );
        assert_eq!(
            loader.loads.load(AtomicOrdering::SeqCst),
            2,
            "new context loaded"
        );
        assert!(rt.is_loaded(), "new context is current");
        assert_eq!(
            rt.transcribe_loaded(&[0.0; 160], &hint).unwrap(),
            Transcription::Untimed("Hello world.".to_string()),
            "new Qwen context returns untimed text"
        );

        // Retarget again and drain via unload_if_stale.
        rt.retarget_catalog(SpeechModel::WhisperLargeV3Turbo, path_a, false);
        assert!(
            rt.unload_if_stale(),
            "stale context released by unload_if_stale"
        );
        assert_eq!(
            loader.drops.load(AtomicOrdering::SeqCst),
            2,
            "second context dropped"
        );

        // Reload and test reversible release and explicit unload.
        rt.retarget_catalog(SpeechModel::WhisperLargeV3Turbo, path_b, true);
        rt.warm().unwrap();
        assert!(rt.release(), "reversible release returns true when loaded");
        assert!(!rt.is_loaded(), "cold after release");
        rt.warm().unwrap();
        assert!(rt.unload(), "explicit unload returns true when loaded");
        assert!(!rt.is_loaded(), "cold after unload");
    }

    fn assert_every_method_sends(
        language: Option<&str>,
        configure: fn(SpeechRuntime) -> SpeechRuntime,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let (loader, rt, path_a, _path_b) = fake_catalog_runtime(&dir);
        let rt = configure(rt);
        let _verified = rt.mark_catalog_verified(SpeechModel::ParakeetTdt06bV3, &path_a);
        rt.warm().unwrap();
        let hint = TranscribeHint::default();
        // The outer `Option` is whether the session was called at all.
        let sent = || {
            lock(&loader.last_options)
                .take()
                .map(|options| options.language)
        };
        let expected = Some(language.map(str::to_string));

        let _lazy = rt.transcribe(&[0.0; 160], &hint).unwrap();
        assert_eq!(sent(), expected, "transcribe");
        let _loaded = rt.transcribe_loaded(&[0.0; 160], &hint).unwrap();
        assert_eq!(sent(), expected, "transcribe_loaded");
        let _phrases = rt.transcribe_detailed(&[0.0; 160], &hint).unwrap();
        assert_eq!(sent(), expected, "transcribe_detailed");
    }

    #[test]
    fn every_transcribe_method_sends_english_by_default() {
        assert_every_method_sends(Some("en"), |rt| rt);
    }

    #[test]
    fn every_transcribe_method_sends_the_language_set_with_with_language() {
        assert_every_method_sends(Some("ja"), |rt| rt.with_language("ja"));
    }

    #[test]
    fn every_transcribe_method_sends_no_language_after_with_detected_language() {
        assert_every_method_sends(None, SpeechRuntime::with_detected_language);
    }

    #[test]
    fn the_last_language_choice_wins() {
        assert_every_method_sends(None, |rt| rt.with_language("ja").with_detected_language());
        assert_every_method_sends(Some("ja"), |rt| {
            rt.with_detected_language().with_language("ja")
        });
    }

    #[test]
    fn transcribe_returns_the_session_error_for_an_unsupported_language() {
        let dir = tempfile::tempdir().unwrap();
        let mut loader = FakeLoader::new(sample_transcript());
        loader.run_error = Some("unsupported language (status 10)".to_string());
        let rt = SpeechRuntime::with_catalog_loader(
            Arc::new(loader),
            SpeechModel::ParakeetTdt06bV3,
            dir.path().join("a.gguf"),
            true,
            None,
        )
        .with_language("ja");

        assert_eq!(
            rt.transcribe(&[0.0; 160], &TranscribeHint::default()),
            Err(PortError("unsupported language (status 10)".to_string()))
        );
    }
}
