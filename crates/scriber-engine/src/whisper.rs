//! Speech to text: whisper.cpp through whisper-rs.

use std::path::{Path, PathBuf};

use scriber_core::ports::{Phrase, PortError, TranscribeHint, Transcriber, Transcription, fail};
use scriber_core::speech::SpeechModel;
use scriber_core::sync::LoadOnce;
use scriber_core::transcript::samples_at;
use whisper_rs::{
    FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters, WhisperSegment,
    WhisperVadContext, WhisperVadContextParams, WhisperVadParams,
};

use crate::extract::VadSettings;

/// The beam width of every decode.
pub(crate) const BEAM_SIZE: i32 = 5;
/// The beam search patience of every decode (whisper.cpp's "unset").
pub(crate) const BEAM_PATIENCE: f32 = -1.0;
/// The language every decode is forced to.
pub(crate) const LANGUAGE: &str = "en";

/// whisper.cpp, on Metal on macOS and on the CPU by default on Linux (or on
/// Vulkan on Linux when built with the opt-in `vulkan` feature); the model
/// loads on demand (warm-up, explicit load, or eager transcription), can be
/// released reversibly with `release` and loaded again, and is freed
/// terminally with `unload`.
pub struct Whisper {
    source: Source,
    context: LoadOnce<WhisperContext>,
    gpu_device: Option<i32>,
}

/// Where [`Whisper`] looks for its model.
enum Source {
    /// A fixed file.
    Fixed(PathBuf),
    /// `store::model_path` under this data folder.
    DataDir(PathBuf),
}

impl Source {
    /// The model file.
    fn resolve(&self) -> PathBuf {
        match self {
            Self::Fixed(path) => path.clone(),
            Self::DataDir(data_dir) => data_dir.join(scriber_core::store::model_path(
                &crate::DataDir::new(data_dir.clone()),
            )),
        }
    }
}

/// One Whisper segment with everything the decoder reports about it, for
/// measurement (the study-104 extractor); the app uses only [`Phrase`].
#[derive(Debug, Clone, PartialEq)]
pub struct DetailedPhrase {
    /// The text and span, exactly as [`Transcriber::transcribe`] gives them.
    pub phrase: Phrase,
    /// Whisper's probability that the segment holds no speech.
    pub no_speech_probability: f32,
    /// Every token of the segment, in order, special ones included.
    pub tokens: Vec<DetailedToken>,
}

/// One token of a [`DetailedPhrase`].
#[derive(Debug, Clone, PartialEq)]
pub struct DetailedToken {
    /// The token id in the model's vocabulary.
    pub id: i32,
    /// True for a special token (end of text, timestamps and the like): an
    /// id at or above the model's end-of-text token.
    pub special: bool,
    /// The token's text, lossily decoded.
    pub text: String,
    /// The token's probability.
    pub probability: f32,
    /// The token's log probability.
    pub log_probability: f32,
}

impl Whisper {
    /// A transcriber for the ggml model at `path`. Loads nothing: the
    /// warm-up or the first transcription does.
    #[must_use]
    pub fn new(path: PathBuf) -> Self {
        whisper_rs::install_logging_hooks();
        Self {
            source: Source::Fixed(path),
            context: LoadOnce::default(),
            gpu_device: None,
        }
    }

    /// A transcriber for the ggml model at `path` that selects the zero-based
    /// GPU device index `gpu_device` (passed through to whisper-rs in ggml's
    /// registry order when the model loads). Loads nothing during
    /// construction: the warm-up or the first transcription loads the model.
    ///
    /// # Errors
    ///
    /// Returns [`PortError`] if `gpu_device` is negative.
    pub fn with_gpu_device(path: PathBuf, gpu_device: i32) -> Result<Self, PortError> {
        if gpu_device < 0 {
            return Err(PortError(format!(
                "GPU device index must be non-negative, got {gpu_device}"
            )));
        }
        let mut whisper = Self::new(path);
        whisper.gpu_device = Some(gpu_device);
        Ok(whisper)
    }

    /// A transcriber for the model in `data_dir`, found through
    /// `scriber_core::store::model_path`. `store::model_path` answers an
    /// absolute path when `settings.json`'s `model_folder` is set, and
    /// `Path::join` replaces the base with an absolute argument, so the
    /// configured folder wins; when it is unset the relative
    /// `models/ggml-large-v3-turbo.bin` is joined onto the data folder — the
    /// same file `download::fetch` writes, because `DataDir::write` also does
    /// `root.join(path)` (`src/files.rs:34-38`).
    #[must_use]
    pub fn in_data_dir(data_dir: PathBuf) -> Self {
        whisper_rs::install_logging_hooks();
        Self {
            source: Source::DataDir(data_dir),
            context: LoadOnce::default(),
            gpu_device: None,
        }
    }

    fn load(&self) -> Result<WhisperContext, PortError> {
        let params = context_params(self.gpu_device);
        WhisperContext::new_with_params(self.source.resolve(), params).map_err(fail)
    }

    /// Transcribes `samples` with the same parameters as
    /// [`Transcriber::transcribe`] (and the same load-once model), reporting
    /// each phrase's no-speech probability and its tokens as well.
    ///
    /// # Errors
    ///
    /// The model cannot be loaded, or whisper.cpp fails.
    pub fn transcribe_detailed(
        &self,
        samples: &[f32],
        prompt: Option<&str>,
    ) -> Result<Vec<DetailedPhrase>, PortError> {
        self.context.with(&mut || self.load(), &mut |m| {
            decode_detailed(m, samples, prompt)
        })
    }
}

impl Transcriber for Whisper {
    fn active_model(&self) -> SpeechModel {
        SpeechModel::WhisperLargeV3Turbo
    }

    fn missing_model(&self) -> Option<String> {
        let path = self.source.resolve();
        (!path.is_file()).then(|| path.display().to_string())
    }

    fn is_loaded(&self) -> bool {
        self.context.is_loaded()
    }

    fn warm(&self) -> Result<(), PortError> {
        self.context.with(&mut || self.load(), &mut |_| Ok(()))
    }

    fn transcribe(
        &self,
        samples: &[f32],
        hint: &TranscribeHint,
    ) -> Result<Transcription, PortError> {
        self.context
            .with(&mut || self.load(), &mut |m| {
                decode(m, samples, hint.prompt.as_deref())
            })
            .map(Transcription::Timed)
    }

    fn transcribe_loaded(
        &self,
        samples: &[f32],
        hint: &TranscribeHint,
    ) -> Result<Transcription, PortError> {
        self.context
            .with_loaded(&mut |m| decode(m, samples, hint.prompt.as_deref()))
            .map(Transcription::Timed)
    }

    fn release(&self) -> bool {
        self.context.release()
    }

    fn unload(&self) -> bool {
        self.context.close()
    }
}

/// Context parameters for loading a Whisper model: upstream defaults when no
/// GPU device index was configured, or GPU enabled with the explicit index.
fn context_params(gpu_device: Option<i32>) -> WhisperContextParameters<'static> {
    let mut params = WhisperContextParameters::default();
    if let Some(id) = gpu_device {
        let _params = params.use_gpu(true).gpu_device(id);
    }
    params
}

/// The parameters of every decode: beam search (beam 5), English,
/// non-speech tokens suppressed, and the prompt when there is one.
fn full_params(prompt: Option<&str>) -> FullParams<'_, '_> {
    let beam = SamplingStrategy::BeamSearch {
        beam_size: BEAM_SIZE,
        patience: BEAM_PATIENCE,
    };
    let mut params = FullParams::new(beam);
    params.set_language(Some(LANGUAGE));
    params.set_suppress_nst(true);
    if let Some(prompt) = prompt {
        params.set_initial_prompt(prompt);
    }
    params
}

/// The text and span of one Whisper segment.
fn phrase(s: &WhisperSegment<'_>) -> Result<Phrase, PortError> {
    let text = s.to_str_lossy().map_err(fail)?;
    Ok(Phrase {
        text: text.into_owned(),
        start: samples_at(s.start_timestamp()),
        end: samples_at(s.end_timestamp()),
    })
}

fn decode(
    model: &WhisperContext,
    pcm: &[f32],
    prompt: Option<&str>,
) -> Result<Vec<Phrase>, PortError> {
    let mut state = model.create_state().map_err(fail)?;
    state.full(full_params(prompt), pcm).map_err(fail)?;
    state.as_iter().map(|s| phrase(&s)).collect()
}

fn decode_detailed(
    model: &WhisperContext,
    pcm: &[f32],
    prompt: Option<&str>,
) -> Result<Vec<DetailedPhrase>, PortError> {
    let eot = model.token_eot();
    let mut state = model.create_state().map_err(fail)?;
    state.full(full_params(prompt), pcm).map_err(fail)?;
    state
        .as_iter()
        .map(|s| {
            let tokens = (0..s.n_tokens())
                .map(|i| {
                    let token = s
                        .get_token(i)
                        .ok_or_else(|| PortError(format!("token {i} out of range")))?;
                    let data = token.token_data();
                    Ok(DetailedToken {
                        id: data.id,
                        special: data.id >= eot,
                        text: token.to_str_lossy().map_err(fail)?.into_owned(),
                        probability: token.token_probability(),
                        log_probability: data.plog,
                    })
                })
                .collect::<Result<Vec<_>, PortError>>()?;
            Ok(DetailedPhrase {
                phrase: phrase(&s)?,
                no_speech_probability: s.no_speech_probability(),
                tokens,
            })
        })
        .collect()
}

/// The speech spans (start and end in seconds) that the Silero VAD model at
/// `model_path` finds in `samples` (16 kHz mono), run standalone through
/// whisper.cpp's VAD context with `settings`; the maximum speech duration,
/// the samples overlap, the thread count and the GPU use stay at whisper-rs's
/// defaults. Each call loads the model and starts from a fresh state.
///
/// # Errors
///
/// The path is not UTF-8 or holds a NUL byte, the model cannot be loaded,
/// or whisper.cpp fails.
pub fn vad_spans(
    model_path: &Path,
    samples: &[f32],
    settings: &VadSettings,
) -> Result<Vec<(f64, f64)>, PortError> {
    let path = model_path
        .to_str()
        .filter(|p| !p.contains('\0'))
        .ok_or_else(|| PortError(format!("unusable VAD model path {}", model_path.display())))?;
    let mut ctx = WhisperVadContext::new(path, WhisperVadContextParams::new()).map_err(fail)?;
    let mut params = WhisperVadParams::new();
    params.set_threshold(settings.threshold);
    params.set_min_silence_duration(settings.min_silence_duration_ms);
    params.set_speech_pad(settings.speech_pad_ms);
    params.set_min_speech_duration(settings.min_speech_duration_ms);
    let segments = ctx.segments_from_samples(params, samples).map_err(fail)?;
    // whisper.cpp reports VAD timestamps in centiseconds.
    Ok(segments
        .map(|s| (f64::from(s.start) / 100.0, f64::from(s.end) / 100.0))
        .collect())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use scriber_core::ports::{PortError, TranscribeHint, Transcriber};
    use scriber_core::speech::SpeechModel;
    use tempfile::TempDir;
    use whisper_rs::WhisperContextParameters;

    use super::{Whisper, context_params};

    #[test]
    fn active_model_is_fixed_whisper_without_loading_context() -> Result<(), PortError> {
        let fixed = Whisper::new(PathBuf::from("/nonexistent/model.bin"));
        let in_dir = Whisper::in_data_dir(PathBuf::from("/nonexistent/data"));
        let gpu = Whisper::with_gpu_device(PathBuf::from("/nonexistent/model.bin"), 0)?;

        for (label, adapter) in [
            ("new", &fixed),
            ("in_data_dir", &in_dir),
            ("with_gpu_device", &gpu),
        ] {
            assert_eq!(
                adapter.active_model(),
                SpeechModel::WhisperLargeV3Turbo,
                "{label}: fixed Whisper active_model identity"
            );
            assert!(
                !adapter.is_loaded(),
                "{label}: active_model does not load a Whisper context"
            );
        }
        Ok(())
    }

    #[test]
    fn with_gpu_device_rejects_negative_indices() {
        for device in [-1, i32::MIN] {
            let err =
                Whisper::with_gpu_device(PathBuf::from("/nonexistent/model.bin"), device).err();
            assert!(
                err.as_ref().is_some_and(|PortError(msg)| !msg.is_empty()),
                "Whisper::with_gpu_device must reject negative index {device} with a non-empty PortError"
            );
        }
    }

    #[test]
    fn with_gpu_device_stores_explicit_index() -> Result<(), PortError> {
        for device in [0, 2, i32::MAX] {
            let whisper =
                Whisper::with_gpu_device(PathBuf::from("/nonexistent/model.bin"), device)?;
            assert_eq!(
                whisper.gpu_device,
                Some(device),
                "Whisper::with_gpu_device must store the explicit GPU device index {device}"
            );
        }
        Ok(())
    }

    #[test]
    fn with_gpu_device_resolves_fixed_model_path() -> Result<(), Box<dyn std::error::Error>> {
        let dir = TempDir::new()?;
        for device in [0, 2] {
            let path = dir.path().join(format!("missing-model-{device}.bin"));
            let whisper = Whisper::with_gpu_device(path.clone(), device)?;
            assert_eq!(
                whisper.missing_model(),
                Some(path.display().to_string()),
                "Transcriber::missing_model on Whisper::with_gpu_device(..., {device}) must resolve the supplied fixed model path"
            );
        }
        Ok(())
    }

    #[test]
    fn existing_constructors_leave_gpu_device_unset() {
        let fixed = Whisper::new(PathBuf::from("/nonexistent/model.bin"));
        assert_eq!(
            fixed.gpu_device, None,
            "Whisper::new must leave gpu_device unset"
        );
        let in_dir = Whisper::in_data_dir(PathBuf::from("/nonexistent/data"));
        assert_eq!(
            in_dir.gpu_device, None,
            "Whisper::in_data_dir must leave gpu_device unset"
        );
    }

    #[test]
    fn context_params_none_preserves_upstream_defaults() {
        let expected = WhisperContextParameters::default();
        let actual = context_params(None);
        assert_eq!(
            actual.use_gpu, expected.use_gpu,
            "context_params(None) must preserve WhisperContextParameters::default().use_gpu"
        );
        assert_eq!(
            actual.gpu_device, expected.gpu_device,
            "context_params(None) must preserve WhisperContextParameters::default().gpu_device"
        );
    }

    #[test]
    fn context_params_some_enables_gpu_and_sets_device() {
        for device in [0, 2] {
            let params = context_params(Some(device));
            assert!(
                params.use_gpu,
                "context_params(Some({device})) must enable use_gpu"
            );
            assert_eq!(
                params.gpu_device, device,
                "context_params(Some({device})) must set gpu_device to {device}"
            );
        }
    }

    #[test]
    fn unloaded_and_closed_adapter_lifecycle_without_hardware()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = TempDir::new()?;
        let model_path = dir.path().join("models/ggml-large-v3-turbo.bin");
        let whisper = Whisper::in_data_dir(dir.path().to_path_buf());
        let hint = TranscribeHint {
            terms: vec!["Scriber".to_string()],
            prompt: Some("Glossary: Scriber.".to_string()),
            context: Some("recent turn".to_string()),
        };

        assert_eq!(
            whisper.active_model(),
            SpeechModel::WhisperLargeV3Turbo,
            "active_model reports fixed Whisper identity while unloaded"
        );
        assert_eq!(
            whisper.missing_model(),
            Some(model_path.display().to_string()),
            "missing_model reports absent file in data dir"
        );
        assert!(!whisper.is_loaded(), "fresh whisper adapter is not loaded");
        assert!(
            !whisper.release(),
            "release on an unloaded adapter returns false"
        );
        assert_eq!(
            whisper.transcribe_loaded(&[0.5; 16], &hint),
            Err(PortError::from(scriber_core::sync::NotLoaded)),
            "transcribe_loaded refuses an unloaded adapter without attempting to load"
        );

        std::fs::create_dir_all(model_path.parent().ok_or("model parent")?)?;
        std::fs::write(&model_path, b"not-a-ggml")?;
        assert_eq!(
            whisper.missing_model(),
            None,
            "missing_model reports present file without touching context"
        );
        assert_eq!(
            whisper.active_model(),
            SpeechModel::WhisperLargeV3Turbo,
            "active_model reports fixed Whisper identity with file on disk"
        );
        assert!(
            !whisper.is_loaded(),
            "presence probe and active_model do not load the context"
        );

        assert!(
            !whisper.unload(),
            "unload on an unloaded adapter returns false and closes it"
        );
        assert_eq!(
            whisper.active_model(),
            SpeechModel::WhisperLargeV3Turbo,
            "active_model remains fixed Whisper identity after unload"
        );
        assert!(!whisper.is_loaded(), "closed adapter stays unloaded");
        assert!(
            !whisper.release(),
            "release on a closed adapter returns false"
        );
        assert_eq!(
            whisper.transcribe_loaded(&[0.5; 16], &hint),
            Err(PortError::from(scriber_core::sync::Closed)),
            "transcribe_loaded reports Closed after unload"
        );
        assert_eq!(
            whisper.warm(),
            Err(PortError::from(scriber_core::sync::Closed)),
            "warm reports Closed after unload"
        );
        assert_eq!(
            whisper.transcribe(&[0.5; 16], &hint),
            Err(PortError::from(scriber_core::sync::Closed)),
            "transcribe reports Closed after unload"
        );
        Ok(())
    }
}
