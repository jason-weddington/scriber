//! The catalog of local speech recognition models, their capabilities,
//! plain-language Settings trade-off notes, pure automatic selection, and
//! third-party attributions.
//!
//! Pure module: no I/O, no environment inspection, no file modification.
//! Callers verify installed files on disk and supply compute-backend and
//! language qualifications.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::download::Source;

/// Hugging Face base prefix for pinned `resolve/main` downloads.
const HF_BASE: &str = "https://huggingface.co";

const PARAKEET_REPO: &str = "handy-computer/parakeet-tdt-0.6b-v3-gguf";
const PARAKEET_FILE: &str = "parakeet-tdt-0.6b-v3-Q8_0.gguf";
const PARAKEET_BYTES: u64 = 739_508_576;
const PARAKEET_SHA256: &str = "5859f77944efcd8eafa23a6350731960b2b55b2203df51f319665c807d802cc7";

const QWEN_REPO: &str = "handy-computer/Qwen3-ASR-1.7B-gguf";
const QWEN_FILE: &str = "Qwen3-ASR-1.7B-Q8_0.gguf";
const QWEN_BYTES: u64 = 2_185_030_624;
const QWEN_SHA256: &str = "9a0d81792dfea2d5f278b8a63deb3ea6e02139ce42c2301f32ea19c4f77526b7";

const WHISPER_REPO: &str = "handy-computer/whisper-large-v3-turbo-gguf";
const WHISPER_FILE: &str = "whisper-large-v3-turbo-Q8_0.gguf";
const WHISPER_BYTES: u64 = 886_381_728;
const WHISPER_SHA256: &str = "257aa7ec9121c22c167d5e2c49e3e76b4ba0e6e27ebc13074eba0a80f8190220";

/// Derives a pinned Hugging Face `resolve/main` URL from `repo` and `filename`.
fn resolve_url(repo: &str, filename: &str) -> String {
    format!("{HF_BASE}/{repo}/resolve/main/{filename}")
}

/// A user-selectable speech recognition model in the catalog.
///
/// Variant declaration order (`Parakeet`, `Qwen`, `Whisper`) is the
/// deterministic catalog order used for display and tie-breaking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum SpeechModel {
    /// NVIDIA `NeMo` Parakeet TDT 0.6B v3 (8-bit quantized GGUF).
    #[serde(rename = "parakeet-tdt-0.6b-v3")]
    ParakeetTdt06bV3,
    /// Alibaba Qwen3-ASR 1.7B (8-bit quantized GGUF).
    #[serde(rename = "qwen3-asr-1.7b")]
    Qwen3Asr17b,
    /// `OpenAI` Whisper large-v3-turbo (8-bit quantized GGUF, pinned by Gate 1).
    #[serde(rename = "whisper-large-v3-turbo")]
    WhisperLargeV3Turbo,
}

impl SpeechModel {
    /// Every catalog model in deterministic catalog order: Parakeet, Qwen,
    /// Whisper.
    pub const ALL: [Self; 3] = [
        Self::ParakeetTdt06bV3,
        Self::Qwen3Asr17b,
        Self::WhisperLargeV3Turbo,
    ];

    /// The stable kebab-case identifier for this model.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::ParakeetTdt06bV3 => "parakeet-tdt-0.6b-v3",
            Self::Qwen3Asr17b => "qwen3-asr-1.7b",
            Self::WhisperLargeV3Turbo => "whisper-large-v3-turbo",
        }
    }

    /// Parses a kebab-case model identifier.
    #[must_use]
    pub fn from_id(id: &str) -> Option<Self> {
        match id {
            "parakeet-tdt-0.6b-v3" => Some(Self::ParakeetTdt06bV3),
            "qwen3-asr-1.7b" => Some(Self::Qwen3Asr17b),
            "whisper-large-v3-turbo" => Some(Self::WhisperLargeV3Turbo),
            _ => None,
        }
    }

    /// The pinned GGUF filename for this model inside the model folder.
    #[must_use]
    pub const fn filename(self) -> &'static str {
        match self {
            Self::ParakeetTdt06bV3 => PARAKEET_FILE,
            Self::Qwen3Asr17b => QWEN_FILE,
            Self::WhisperLargeV3Turbo => WHISPER_FILE,
        }
    }

    /// The full catalog specification for this model.
    #[must_use]
    pub fn spec(self) -> SpeechModelSpec {
        match self {
            Self::ParakeetTdt06bV3 => SpeechModelSpec {
                id: Self::ParakeetTdt06bV3,
                name: "Parakeet TDT 0.6B v3".to_string(),
                filename: PARAKEET_FILE.to_string(),
                bytes: PARAKEET_BYTES,
                sha256: PARAKEET_SHA256.to_string(),
                url: resolve_url(PARAKEET_REPO, PARAKEET_FILE),
                languages: "25 European languages".to_string(),
                licence: "CC-BY-4.0".to_string(),
                timing: Timing::Timed,
                hints: HintSupport::Vocabulary,
                tradeoffs: TradeoffNotes {
                    accuracy: "High accuracy on everyday and long dictations with timed phrases."
                        .to_string(),
                    size_memory: "Smallest download and lowest memory footprint.".to_string(),
                    speed: "Fastest local decoding on supported GPUs.".to_string(),
                    languages: "Covers 25 European languages.".to_string(),
                    licence: "CC-BY-4.0 licence with attribution.".to_string(),
                },
            },
            Self::Qwen3Asr17b => SpeechModelSpec {
                id: Self::Qwen3Asr17b,
                name: "Qwen3-ASR 1.7B".to_string(),
                filename: QWEN_FILE.to_string(),
                bytes: QWEN_BYTES,
                sha256: QWEN_SHA256.to_string(),
                url: resolve_url(QWEN_REPO, QWEN_FILE),
                languages: "30 languages".to_string(),
                licence: "Apache-2.0".to_string(),
                timing: Timing::Untimed,
                hints: HintSupport::VocabularyAndContext,
                tradeoffs: TradeoffNotes {
                    accuracy: "Highest recognition accuracy with vocabulary and recent-context hints; returns untimed text."
                        .to_string(),
                    size_memory: "Largest download and highest memory footprint.".to_string(),
                    speed: "Moderate decoding speed; faster than Whisper on GPU.".to_string(),
                    languages: "Covers 30 languages.".to_string(),
                    licence: "Apache-2.0 permissive licence.".to_string(),
                },
            },
            Self::WhisperLargeV3Turbo => SpeechModelSpec {
                id: Self::WhisperLargeV3Turbo,
                name: "Whisper large-v3-turbo".to_string(),
                filename: WHISPER_FILE.to_string(),
                bytes: WHISPER_BYTES,
                sha256: WHISPER_SHA256.to_string(),
                url: resolve_url(WHISPER_REPO, WHISPER_FILE),
                languages: "99 languages".to_string(),
                licence: "MIT".to_string(),
                timing: Timing::Timed,
                hints: HintSupport::InitialPrompt,
                tradeoffs: TradeoffNotes {
                    accuracy: "Reliable general-purpose accuracy with timed phrases and initial prompt hints."
                        .to_string(),
                    size_memory: "Medium download and moderate memory footprint.".to_string(),
                    speed: "Baseline decoding speed across GPU and CPU backends.".to_string(),
                    languages: "Covers 99 languages.".to_string(),
                    licence: "MIT permissive licence.".to_string(),
                },
            },
        }
    }

    /// The pinned download [`Source`] for this model. Callers may override
    /// `url` with [`Self::source_with_url`] to download from a mirror while
    /// keeping the pinned size and SHA-256.
    #[must_use]
    pub fn source(self) -> Source {
        self.spec().source()
    }

    /// Builds a download [`Source`] for this model whose URL is replaced by
    /// `url` while keeping the catalog's pinned byte length and SHA-256.
    #[must_use]
    pub fn source_with_url(self, url: impl Into<String>) -> Source {
        self.spec().source_with_url(url)
    }
}

impl fmt::Display for SpeechModel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
    }
}

/// Whether a speech model emits phrase-level timestamps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Timing {
    /// Emits timed phrases with sample spans.
    Timed,
    /// Emits untimed transcript text without fabricated timestamps.
    Untimed,
}

/// Per-model speech-recognition hint capability budgets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HintBudgets {
    /// Maximum character length of a Whisper-style initial prompt, or `None`
    /// when the model does not accept free-text initial prompts.
    pub prompt_max_chars: Option<usize>,
    /// Maximum number of structured vocabulary terms, or `None` when the model
    /// does not accept structured vocabulary lists.
    pub vocab_max_terms: Option<usize>,
    /// Maximum character length of recent conversation context, or `None` when
    /// the model does not accept conversation context.
    pub context_max_chars: Option<usize>,
}

/// What hint inputs a speech model accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum HintSupport {
    /// Priority-ordered vocabulary terms.
    Vocabulary,
    /// Priority-ordered vocabulary terms plus recent conversation context.
    VocabularyAndContext,
    /// Initial style-and-glossary prompt string.
    InitialPrompt,
}

impl HintSupport {
    /// Capability budgets for this hint mode.
    #[must_use]
    pub const fn budgets(self) -> HintBudgets {
        match self {
            Self::InitialPrompt => HintBudgets {
                prompt_max_chars: Some(crate::vocabulary::MAX_PROMPT_CHARS),
                vocab_max_terms: None,
                context_max_chars: None,
            },
            Self::Vocabulary => HintBudgets {
                prompt_max_chars: None,
                vocab_max_terms: Some(crate::cleanup::MAX_TERMS),
                context_max_chars: None,
            },
            Self::VocabularyAndContext => HintBudgets {
                prompt_max_chars: None,
                vocab_max_terms: Some(crate::cleanup::MAX_TERMS),
                context_max_chars: Some(crate::vocabulary::MAX_PROMPT_CHARS),
            },
        }
    }
}

/// Plain-language qualitative Settings trade-off notes for a model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TradeoffNotes {
    /// Recognition accuracy and output-behaviour note.
    pub accuracy: String,
    /// Download size and memory footprint note.
    pub size_memory: String,
    /// Decoding speed note.
    pub speed: String,
    /// Language coverage note.
    pub languages: String,
    /// Licence note.
    pub licence: String,
}

/// Static catalog entry for one speech recognition model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SpeechModelSpec {
    /// Stable kebab-case model identifier.
    pub id: SpeechModel,
    /// Human-readable display name.
    pub name: String,
    /// GGUF filename inside the model folder.
    pub filename: String,
    /// Exact expected file size in bytes.
    pub bytes: u64,
    /// Exact expected SHA-256 digest in lowercase hex.
    pub sha256: String,
    /// Default pinned Hugging Face `resolve/main` download URL.
    pub url: String,
    /// Supported language summary.
    pub languages: String,
    /// Short SPDX licence identifier.
    pub licence: String,
    /// Whether the model emits timed phrases or untimed text.
    pub timing: Timing,
    /// What hint inputs the model accepts.
    pub hints: HintSupport,
    /// Plain-language trade-off notes for Settings.
    pub tradeoffs: TradeoffNotes,
}

impl SpeechModelSpec {
    /// Builds a download [`Source`] pinned to this model's URL, size, and
    /// SHA-256.
    #[must_use]
    pub fn source(&self) -> Source {
        Source {
            url: self.url.clone(),
            bytes: self.bytes,
            sha256: self.sha256.clone(),
        }
    }

    /// Builds a download [`Source`] with `url` replacing the default URL while
    /// keeping this model's pinned byte length and SHA-256.
    #[must_use]
    pub fn source_with_url(&self, url: impl Into<String>) -> Source {
        Source {
            url: url.into(),
            bytes: self.bytes,
            sha256: self.sha256.clone(),
        }
    }

    /// Per-model speech hint capability budgets derived from [`Self::hints`].
    #[must_use]
    pub const fn hint_budgets(&self) -> HintBudgets {
        self.hints.budgets()
    }

    /// Maximum character length of an initial prompt, or `None` when unsupported.
    #[must_use]
    pub const fn prompt_max_chars(&self) -> Option<usize> {
        self.hint_budgets().prompt_max_chars
    }

    /// Maximum number of structured vocabulary terms, or `None` when unsupported.
    #[must_use]
    pub const fn vocab_max_terms(&self) -> Option<usize> {
        self.hint_budgets().vocab_max_terms
    }

    /// Maximum character length of recent conversation context, or `None` when unsupported.
    #[must_use]
    pub const fn context_max_chars(&self) -> Option<usize> {
        self.hint_budgets().context_max_chars
    }
}

/// Every speech model in deterministic catalog order (`Parakeet`, `Qwen`,
/// `Whisper`).
#[must_use]
pub fn catalog() -> Vec<SpeechModelSpec> {
    SpeechModel::ALL
        .into_iter()
        .map(SpeechModel::spec)
        .collect()
}

/// The speech model catalog together with the caller-verified installed
/// subset.
///
/// Membership in [`Self::installed`] means the caller verified the model file
/// on disk (size and SHA-256); absence means unverified or absent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SpeechModelsInfo {
    /// Every catalog model, in catalog order.
    pub models: Vec<SpeechModelSpec>,
    /// Caller-verified installed models, deduplicated in catalog order.
    pub installed: Vec<SpeechModel>,
}

impl SpeechModelsInfo {
    /// Builds a catalog snapshot from caller-verified `installed` models,
    /// deduplicated and ordered in deterministic catalog order.
    #[must_use]
    pub fn new(installed: impl IntoIterator<Item = SpeechModel>) -> Self {
        let given: Vec<SpeechModel> = installed.into_iter().collect();
        let ordered = SpeechModel::ALL
            .into_iter()
            .filter(|model| given.contains(model))
            .collect();
        Self {
            models: catalog(),
            installed: ordered,
        }
    }
}

/// Caller-supplied compute backend qualification for automatic model choice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    /// Qualified Apple Metal GPU backend.
    Metal,
    /// Qualified hardware Vulkan GPU backend (excludes software rasterizers).
    Vulkan,
    /// CPU backend; Parakeet requires verified real-time speed on CPU.
    Cpu {
        /// Whether real-time speed on CPU has been verified.
        realtime_verified: bool,
    },
    /// No supported or qualified backend is available.
    Unsupported,
}

impl Backend {
    /// Whether this backend qualifies for automatic Parakeet selection.
    #[must_use]
    pub const fn supports_parakeet(self) -> bool {
        match self {
            Self::Metal | Self::Vulkan => true,
            Self::Cpu { realtime_verified } => realtime_verified,
            Self::Unsupported => false,
        }
    }
}

/// Caller-supplied spoken language qualification for automatic model choice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LanguageSupport {
    /// One of Parakeet TDT 0.6B v3's 25 supported European languages.
    ParakeetEuropean,
    /// Any other language (or unspecified).
    Other,
}

/// Caller-supplied facts used by [`select_model`].
///
/// Selection is pure: it performs no I/O, reads no host state, and never
/// modifies installed files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectionContext {
    /// Caller-verified catalog models already installed on disk.
    pub installed: Vec<SpeechModel>,
    /// Caller-supplied compute backend qualification.
    pub backend: Backend,
    /// Caller-supplied language qualification.
    pub language: LanguageSupport,
}

/// Selects the effective speech model from an optional explicit request and
/// caller-supplied facts.
///
/// Precedence:
/// 1. An explicit `requested` model always wins, even if uninstalled or
///    unqualified on the current backend or language.
/// 2. Otherwise (automatic), preserves the first caller-verified installed
///    model in catalog order (`Parakeet`, `Qwen`, `Whisper`).
/// 3. On a fresh install, picks [`SpeechModel::ParakeetTdt06bV3`] when both
///    backend and language qualify for Parakeet.
/// 4. Otherwise falls back to [`SpeechModel::WhisperLargeV3Turbo`].
#[must_use]
pub fn select_model(requested: Option<SpeechModel>, context: &SelectionContext) -> SpeechModel {
    if let Some(model) = requested {
        return model;
    }
    if let Some(installed) = SpeechModel::ALL
        .into_iter()
        .find(|model| context.installed.contains(model))
    {
        return installed;
    }
    if context.backend.supports_parakeet() && context.language == LanguageSupport::ParakeetEuropean
    {
        SpeechModel::ParakeetTdt06bV3
    } else {
        SpeechModel::WhisperLargeV3Turbo
    }
}

const ABOUT_CREDITS: &str = "\
Speech Models\n\
- Parakeet TDT 0.6B v3 — NVIDIA NeMo (nvidia/parakeet-tdt-0.6b-v3), CC-BY-4.0. Converted to 8-bit quantized GGUF (Q8_0).\n\
- Qwen3-ASR-1.7B — Alibaba Qwen (Qwen/Qwen3-ASR-1.7B), Apache-2.0. Converted to 8-bit quantized GGUF (Q8_0).\n\
- Whisper large-v3-turbo — OpenAI, MIT.\n\
\n\
Libraries & Word Lists\n\
- transcribe.cpp — MIT.\n\
- SCOWL 2020.12.07 English Word Lists — Kevin Atkinson and contributors.\n\
\n\
Fonts & Icons\n\
- Instrument Sans and Commit Mono — Their authors, SIL OFL 1.1.\n\
- Font Awesome Free icons — Fonticons, CC-BY-4.0.";

/// Plain-text third-party credits for the native macOS About box.
#[must_use]
pub const fn about_credits() -> &'static str {
    ABOUT_CREDITS
}
