//! Scriber's dictation engine: [`scriber_core`]'s session with the real
//! adapters around it, for any Rust app.
//!
//! [`Engine::open`] takes a data folder and a [`ModelSource`], downloads the
//! selected catalog speech model when it is missing (reporting progress as
//! [`Event::State`]), warms it up, and then records, pauses, resumes and stops
//! sessions transcribed locally by `transcribe-cpp`. Jobs (transcription,
//! warm-up, download) run on plain named std threads: there is no async
//! runtime and no Tauri. The Scriber desktop app (`apps/desktop/src-tauri`) is
//! one thin client over this crate.
//!
//! With [`EngineConfig::library`] on, every finished session with a
//! transcript is kept in the data folder's recording library
//! ([`Engine::library`]): titled by its start in local time, its audio
//! encoded as M4A by macOS's `afconvert` (kept as WAV where that is
//! missing) and summarized in one sentence by a local Ollama server (an
//! excerpt of the transcript where that is unreachable or when
//! [`EngineConfig::library_summaries`] is off). It is off by
//! default, so an app that embeds the engine keeps no audio it did not ask
//! for.
//!
//! With the `cleanup` setting on ([`Settings::cleanup`]), each finished
//! transcript goes once more to the same Ollama server and model, which fixes
//! misheard glossary terms and spoken self-corrections and answers with a
//! three-field value (the corrected transcript, its replacements and the words
//! the speaker spelled out); the raw Whisper text is used whenever that fails
//! or the reply does not pass the core's check
//! (`scriber_core::cleanup::accept_reply`).
//! While it is on, the engine also keeps the cleanup model loaded in Ollama on a thread of its own ([`Warmer`]), renewing it every [`EngineConfig::keep_warm_every`] and releasing it when cleanup turns off, the model changes or the engine shuts down.
//!
//! ```rust,no_run
//! use std::sync::{Arc, Mutex, mpsc};
//! use std::time::Duration;
//!
//! use scriber_engine::{Engine, EngineConfig, Event};
//!
//! let (tx, rx) = mpsc::channel();
//! let tx = Mutex::new(tx);
//! // Forward to a channel: never call the engine from the callback.
//! let events = Arc::new(move |e: Event| {
//!     let _sent = tx.lock().map(|tx| tx.send(e));
//! });
//! let engine = Engine::open(EngineConfig::new("/path/to/data"), events);
//! engine.record()?;
//! // ... the user speaks ...
//! let text = engine.stop_and_wait(Duration::from_secs(300))?;
//! // On macOS, always before the process exits (see `Engine::shutdown`).
//! let _report = engine.shutdown();
//! # drop((rx, text));
//! # Ok::<(), scriber_engine::EngineError>(())
//! ```

mod clock;
mod device;
mod editor;
mod encode;
pub mod eval;
pub mod extract;
mod files;
mod lexicon;
mod net;
mod ollama;
mod speech_runtime;
mod stream;
mod warm;

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant, SystemTime};

use scriber_core::cleanup;
use scriber_core::dictation::{Dictation, Job};
use scriber_core::library;
use scriber_core::ports::{JobQueue, Library, Ports};
use scriber_core::settings;
use scriber_core::speech::{LanguageSupport, SelectionContext, SpeechModelSpec, select_model};
use scriber_core::store::{self, LEARNED, MODEL_FOLDER, VOCABULARY};
use scriber_core::sync::lock;
use serde::Serialize;

pub use clock::LocalClock;
pub use device::CpalRecorder;
pub use editor::{OPEN, TextEditor};
pub use encode::{AFCONVERT, Afconvert};
pub use files::DataDir;
pub use lexicon::WordList;
pub use net::HttpDownloader;
pub use ollama::{
    CLEANUP_TIMEOUT, KEEP_ALIVE, KEEP_WARM_INTERVAL, OLLAMA_CLOUD_PREFIX, OLLAMA_CLOUD_URL, Ollama,
    RELEASE_TIMEOUT, SUMMARY_TIMEOUT, SYSTEM_PROMPT, TAGS_TIMEOUT, WARM_TIMEOUT, installed_models,
    installed_models_with_auth,
};
pub use scriber_core::app_terms::{AppTerm, RankedTerm};
pub use scriber_core::context;
pub use scriber_core::dictation::{DictationError, ModelLifecycle};
pub use scriber_core::download::Source;
pub use scriber_core::menubar;
pub use scriber_core::model::{
    Action, Download, InputDevices, LibraryEntry, Phase, Settings, Snapshot,
};
pub use scriber_core::ports::{
    Captured, Cleaner, Clipboard, Clock, Downloader, Encoder, Files, LocalTime, Phrase, PortError,
    Recorder, Summarizer, TranscribeHint, Transcriber, Transcription, fail,
};
pub use scriber_core::speech::{SpeechModel, SpeechModelsInfo};
pub use scriber_core::vocabulary::VocabularyOrder;
pub use speech_runtime::{
    ComputeDevice, ComputeDeviceType, DetailedPhrase, DetailedToken, DeviceBackend,
    DeviceSelection, ModelInstallState, SpeechRuntime, compute_devices, vad_spans,
};
pub use stream::{STREAM_CHANNELS, STREAM_DEFAULT_LABEL, STREAM_SAMPLE_RATE, StreamRecorder};
pub use warm::Warmer;

use crate::speech_runtime::{LoadedSession, NativeLoader};
use crate::warm::KeepWarm;

/// Where the speech model comes from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ModelSource {
    /// Catalog-managed model downloaded into `settings.json`'s `model_folder`
    /// (the data folder's `models` when unset) and verified against the pinned
    /// catalog size and SHA-256.
    #[default]
    Catalog,
    /// A caller-owned local GGUF model file on disk. Authoritative for its
    /// model identity and path even when absent or when `settings.json`'s
    /// `speech_model` or `model_folder` changes; never fetched, repaired,
    /// overwritten or relabeled, and [`Engine::download_model`] is refused
    /// with [`DictationError::LocalModel`].
    Local {
        /// Catalog model family whose hints and timing contract apply.
        model: SpeechModel,
        /// Path to the caller-owned local GGUF file.
        path: PathBuf,
    },
}

/// Where the ordinary-word dictionary comes from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum LexiconSource {
    /// The bundled SCOWL 2020.12.07 size-60 English dictionary
    /// ([`WordList::bundled`]), with no host dictionary I/O.
    #[default]
    Bundled,
    /// A UTF-8 word list file on disk ([`WordList::load`]); an unreadable or
    /// non-UTF-8 file leaves the lexicon absent.
    File(PathBuf),
    /// No lexicon attached: ordinary-word filtering is disabled for both
    /// context jargon extraction and vocabulary learning.
    None,
}

/// The local Ollama server that summarizes library entries.
pub const DEFAULT_OLLAMA_URL: &str = "http://127.0.0.1:11434";

/// The Ollama model that summarizes library entries.
pub const DEFAULT_SUMMARY_MODEL: &str = "qwen3.8:27b-mlx";

/// Endpoint and optional initial in-memory API key for Ollama Cloud cleanup
/// (`ollama-cloud:<tag>` cleanup models).
#[derive(Clone, PartialEq, Eq)]
pub struct OllamaCloudConfig {
    /// Base URL for Ollama Cloud requests (default [`OLLAMA_CLOUD_URL`]).
    pub url: String,
    /// Optional in-memory bearer API key; blank or whitespace-only values are
    /// treated as absent, and [`fmt::Debug`] always redacts it.
    pub api_key: Option<String>,
}

impl Default for OllamaCloudConfig {
    fn default() -> Self {
        Self {
            url: OLLAMA_CLOUD_URL.to_string(),
            api_key: None,
        }
    }
}

impl fmt::Debug for OllamaCloudConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OllamaCloudConfig")
            .field("url", &self.url)
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .finish()
    }
}

/// How to open an [`Engine`].
pub struct EngineConfig {
    /// The data folder: the session's audio, its transcript, the default
    /// glossary (`vocabulary.txt`) and, for [`ModelSource::Catalog`], the
    /// catalog models unless `settings.json`'s `model_folder` names another
    /// absolute folder.
    pub data_dir: PathBuf,
    /// Where the speech model comes from (default [`ModelSource::Catalog`]).
    pub model: ModelSource,
    /// Optional model-scoped URL-only mirror overrides for
    /// [`ModelSource::Catalog`]. A matching entry replaces only the download
    /// URL while preserving the pinned catalog size and SHA-256. Ignored for
    /// [`ModelSource::Local`].
    pub catalog_mirrors: BTreeMap<SpeechModel, String>,
    /// Optional explicit compute-device selection (`<backend>@<dddd:bb:dd.f>`).
    /// `None` uses the native default device.
    pub device_selection: Option<DeviceSelection>,
    /// Who owns preparing, loading and releasing the speech model (default
    /// [`ModelLifecycle::Eager`]).
    pub model_lifecycle: ModelLifecycle,
    /// Where a finished transcript is copied; `None` copies it nowhere
    /// (the snapshot's notice still says "Copied to the clipboard.").
    pub clipboard: Option<Arc<dyn Clipboard + Send + Sync>>,
    /// Whether finished sessions are kept in the recording library
    /// (`library/` in the data folder, see [`Engine::library`]).
    pub library: bool,
    /// Whether library entries queue Ollama summary jobs when
    /// [`Self::library`] is on (default `true`). Setting this to `false`
    /// disables library summary work at runtime regardless of
    /// `settings.json`'s `summaries` flag, without rewriting `settings.json`,
    /// while leaving archiving, encoding, cleanup and warm-up unaffected.
    pub library_summaries: bool,
    /// The Ollama server that summarizes library entries and cleans up
    /// transcripts.
    pub ollama_url: String,
    /// Optional Ollama Cloud endpoint and initial in-memory API key for
    /// `ollama-cloud:<tag>` cleanup models (`None` defaults to
    /// [`OLLAMA_CLOUD_URL`] with no key until
    /// [`Engine::set_ollama_cloud_key`] sets one).
    pub ollama_cloud: Option<OllamaCloudConfig>,
    /// The Ollama model that summarizes library entries and cleans up
    /// transcripts: the default model for both summaries and cleanup when
    /// settings.json names none.
    pub summary_model: String,
    /// The program that opens the glossary in a text editor
    /// ([`Engine::open_vocabulary`]); macOS's `open` ([`OPEN`]).
    pub editor: PathBuf,
    /// How often the cleanup model's keep-alive is renewed while the cleanup
    /// setting is on ([`KEEP_WARM_INTERVAL`]).
    pub keep_warm_every: Duration,
    /// Tightbeam's way to feed remote audio: a [`StreamRecorder`] the app
    /// pushes samples into. `None` is the cpal device recorder.
    pub recorder: Option<StreamRecorder>,
    /// The ordinary-word dictionary consulted by context jargon extraction
    /// ([`Engine::set_context`]) and vocabulary learning, resolved once at
    /// open; [`LexiconSource::None`] disables those dictionary checks.
    pub lexicon: LexiconSource,
    /// How `vocabulary.txt` and `learned.txt` are ordered in Whisper's prompt
    /// and AI cleanup's glossary (default [`VocabularyOrder::LearnedFirst`]).
    pub vocabulary_order: VocabularyOrder,
}

impl EngineConfig {
    /// The default model ([`ModelLifecycle::Eager`]), downloaded into
    /// `data_dir`, no clipboard, no library (with [`Self::library_summaries`]
    /// on and [`DEFAULT_OLLAMA_URL`] and [`DEFAULT_SUMMARY_MODEL`] for when
    /// the library is turned on), no Ollama Cloud config, [`OPEN`] as the text
    /// editor, [`KEEP_WARM_INTERVAL`] between keep-alive renewals,
    /// [`LexiconSource::Bundled`] as the ordinary-word dictionary, and
    /// [`VocabularyOrder::LearnedFirst`] as the glossary ordering.
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
            model: ModelSource::default(),
            catalog_mirrors: BTreeMap::new(),
            device_selection: None,
            model_lifecycle: ModelLifecycle::Eager,
            clipboard: None,
            library: false,
            library_summaries: true,
            ollama_url: DEFAULT_OLLAMA_URL.to_string(),
            ollama_cloud: None,
            summary_model: DEFAULT_SUMMARY_MODEL.to_string(),
            editor: PathBuf::from(OPEN),
            keep_warm_every: KEEP_WARM_INTERVAL,
            recorder: None,
            lexicon: LexiconSource::Bundled,
            vocabulary_order: VocabularyOrder::LearnedFirst,
        }
    }
}

/// What the engine reports as it works. More variants may come (a
/// streaming mode, say).
#[derive(Debug, Clone, PartialEq)]
#[expect(
    clippy::large_enum_variant,
    reason = "Snapshot carries the transcript so far; boxing it would change the public Event API"
)]
pub enum Event {
    /// The input level while recording, between 0 and 1, on the audio
    /// thread.
    Level(f64),
    /// The session changed: on the caller's thread with the session lock held
    /// when a method answers a snapshot, or on a job (or scriber-split) thread
    /// with the lock held. The callback must never call engine methods that
    /// take the session lock (they would deadlock); [`Engine::model_status`]
    /// (which takes neither the session lock nor the backend context mutex and
    /// performs no I/O) and [`Engine::set_ollama_cloud_key`] (which takes only
    /// the independent credential lock) are callback-safe exceptions.
    State(Snapshot),
}

/// Identity, catalog verification, presence and residency of the speech model,
/// reported by [`Engine::model_status`] without taking the session lock or the
/// backend's context mutex and without performing I/O.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelStatus {
    /// Saved speech model preference; `None` means Automatic.
    pub requested_model: Option<SpeechModel>,
    /// Active speech model currently selected by the engine.
    pub effective_model: SpeechModel,
    /// Ordered catalog artifact verification states keyed by [`SpeechModel`].
    /// Under [`ModelSource::Local`] or an injected transcriber, entries are
    /// [`ModelInstallState::Unchecked`].
    pub catalog_install_state: BTreeMap<SpeechModel, ModelInstallState>,
    /// Path of the selected speech model when it is missing or invalid; `None`
    /// when installed and verified (Catalog) or present (Local).
    pub missing_path: Option<String>,
    /// Whether the active speech model context is currently resident in memory.
    pub loaded: bool,
    /// Whether this engine was opened with [`ModelSource::Catalog`].
    pub can_download: bool,
}

impl ModelStatus {
    /// Whether the selected speech model file is ready to load.
    #[must_use]
    pub fn is_installed(&self) -> bool {
        self.missing_path.is_none()
    }

    /// Derives [`SpeechModelsInfo`] from the verified catalog entries.
    #[must_use]
    pub fn speech_models_info(&self) -> SpeechModelsInfo {
        SpeechModelsInfo::new(
            self.catalog_install_state
                .iter()
                .filter_map(|(&model, &state)| {
                    (state == ModelInstallState::Verified).then_some(model)
                }),
        )
    }
}

/// Why an engine call did not do what was asked.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EngineError {
    /// The session refused the action; it is unchanged.
    #[error("{0}")]
    Refused(#[from] DictationError),
    /// The session failed, for this reason; retry or discard it.
    #[error("{0}")]
    Failed(String),
    /// The transcript was not ready before the timeout.
    #[error("The transcript was not ready in time.")]
    Timeout,
    /// There is no stopped session to wait for.
    #[error("There is no stopped session to wait for.")]
    NotStopped,
    /// The engine was shut down ([`Engine::shutdown`]); nothing more can be done with it.
    #[error("The engine has shut down.")]
    ShutDown,
    /// The speech model is busy with speech work, a download, a load or a
    /// release.
    #[error("The speech model is busy.")]
    ModelBusy,
    /// The id names no entry in the recording library (or the library is
    /// off).
    #[error("That recording is no longer in the library.")]
    NotInLibrary,
    /// The settings could not be saved, for this reason.
    #[error("Could not save the settings: {0}.")]
    Settings(String),
    /// The glossary could not be opened in the text editor, for this reason.
    #[error("Could not open the vocabulary file: {0}.")]
    Editor(String),
    /// The installed Ollama models could not be listed, for this reason.
    #[error("Local AI needs Ollama: {0}.")]
    Ollama(String),
    /// The input devices could not be listed, for this reason.
    #[error("Could not list the microphones: {0}.")]
    Microphones(String),
}

/// What one [`Engine::shutdown`] call did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShutdownReport {
    /// True only on the call that shut the engine down; later calls (on any
    /// clone) answer false.
    pub first: bool,
    /// True only when this call paused a recording, saving its audio.
    pub paused_recording: bool,
    /// True only when this call freed a loaded speech model.
    pub freed_model: bool,
}

/// Where the recorder reports the input level.
pub type LevelSink = Arc<dyn Fn(f64) + Send + Sync>;

/// The engine's adapters for the microphone, the transcriber, the network
/// and the recording library ([`Engine::with_adapters`] takes others, e.g.
/// fakes).
pub struct Adapters {
    /// The microphone.
    pub recorder: Box<dyn Recorder + Send + Sync>,
    /// Speech to text.
    pub transcriber: Box<dyn Transcriber + Send + Sync>,
    /// The network, for the model's download.
    pub downloader: Box<dyn Downloader + Send + Sync>,
    /// The local time, naming each library entry.
    pub clock: Box<dyn Clock + Send + Sync>,
    /// Compresses each library entry's audio.
    pub encoder: Box<dyn Encoder + Send + Sync>,
    /// Summarizes each library entry.
    pub summarizer: Box<dyn Summarizer + Send + Sync>,
    /// Cleans up each transcript when the setting is on.
    pub cleaner: Box<dyn Cleaner + Send + Sync>,
    /// Keeps the cleanup model loaded while the cleanup setting is on.
    pub warmer: Arc<dyn Warmer + Send + Sync>,
}

/// A level sink that reports each level to `events` as [`Event::Level`].
pub fn level_sink(events: Arc<dyn Fn(Event) + Send + Sync>) -> LevelSink {
    Arc::new(move |l| events(Event::Level(l)))
}

/// A clipboard that copies nowhere, for an engine opened without one.
struct NoClipboard;

impl Clipboard for NoClipboard {
    fn write(&self, _text: &str) -> Result<(), PortError> {
        Ok(())
    }
}

/// Tracks an admitted speech-model job (`Warm` or `Segment`) from queue
/// admission until its backend work completes or unwinds, without relocking
/// the session mutex (because queue admission happens while the current thread
/// already holds that mutex).
struct SpeechJobGuard {
    inner: Arc<Inner>,
    active: bool,
}

impl SpeechJobGuard {
    fn new(inner: Arc<Inner>) -> Self {
        let _prev = inner.speech_jobs.fetch_add(1, Ordering::SeqCst);
        Self {
            inner,
            active: true,
        }
    }

    fn finish(&mut self) {
        if self.active {
            self.active = false;
            let _prev = self.inner.speech_jobs.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

impl Drop for SpeechJobGuard {
    fn drop(&mut self) {
        self.finish();
    }
}

/// Releases one in-flight `Engine::load_model` reservation on return or unwind
/// after the backend context lock has been dropped.
struct LoadGuard(Arc<Inner>);

impl Drop for LoadGuard {
    fn drop(&mut self) {
        let mut session = lock(&self.0.session);
        session.active_loads = session.active_loads.saturating_sub(1);
        self.0.condvar.notify_all();
    }
}

/// Releases the `Engine::unload_model` reservation on return or unwind after
/// the backend context lock has been dropped.
struct ReleaseGuard(Arc<Inner>);

impl Drop for ReleaseGuard {
    fn drop(&mut self) {
        let mut session = lock(&self.0.session);
        session.releasing = false;
        self.0.condvar.notify_all();
    }
}

/// Releases the per-engine speech-model switch reservation (`Session::switching`)
/// on panic unwind; normal paths clear `switching` under the lock and disarm
/// the guard after dropping the lock.
struct SwitchGuard {
    inner: Arc<Inner>,
    disarmed: bool,
}

impl SwitchGuard {
    fn new(inner: Arc<Inner>) -> Self {
        Self {
            inner,
            disarmed: false,
        }
    }
}

impl Drop for SwitchGuard {
    fn drop(&mut self) {
        if !self.disarmed {
            let mut session = lock(&self.inner.session);
            session.switching = false;
            self.inner.condvar.notify_all();
        }
    }
}

/// Callback-safe published snapshot of speech-model identity and install state,
/// protected by its own mutex independent of `session` and backend context locks.
#[derive(Debug, Clone)]
struct PublishedModelStatus {
    requested_model: Option<SpeechModel>,
    effective_model: SpeechModel,
    catalog_install_state: BTreeMap<SpeechModel, ModelInstallState>,
    missing_path: Option<String>,
}

fn unchecked_catalog_state() -> BTreeMap<SpeechModel, ModelInstallState> {
    SpeechModel::ALL
        .into_iter()
        .map(|model| (model, ModelInstallState::Unchecked))
        .collect()
}

/// Shared handle allowing both [`Adapters::transcriber`] and
/// [`CatalogController`] to reference the same [`SpeechRuntime`].
struct SharedRuntime(Arc<SpeechRuntime>);

impl Transcriber for SharedRuntime {
    fn active_model(&self) -> SpeechModel {
        self.0.active_model()
    }

    fn missing_model(&self) -> Option<String> {
        self.0.missing_model()
    }

    fn is_loaded(&self) -> bool {
        self.0.is_loaded()
    }

    fn warm(&self) -> Result<(), PortError> {
        self.0.warm()
    }

    fn transcribe(
        &self,
        samples: &[f32],
        hint: &TranscribeHint,
    ) -> Result<Transcription, PortError> {
        self.0.transcribe(samples, hint)
    }

    fn transcribe_loaded(
        &self,
        samples: &[f32],
        hint: &TranscribeHint,
    ) -> Result<Transcription, PortError> {
        self.0.transcribe_loaded(samples, hint)
    }

    fn release(&self) -> bool {
        self.0.release()
    }

    fn unload(&self) -> bool {
        self.0.unload()
    }
}

struct CatalogResolution {
    effective: SpeechModel,
    path: PathBuf,
    verified: bool,
    install_state: BTreeMap<SpeechModel, ModelInstallState>,
    source: Source,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileSignature {
    len: u64,
    modified: SystemTime,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct VerifiedCacheEntry {
    path: PathBuf,
    sig: FileSignature,
    sha256: String,
}

fn signature_from_metadata(
    is_file: bool,
    len: u64,
    modified: std::io::Result<SystemTime>,
) -> Option<FileSignature> {
    if !is_file {
        return None;
    }
    Some(FileSignature {
        len,
        modified: modified.ok()?,
    })
}

fn observe_regular_file(path: &Path) -> Option<FileSignature> {
    let meta = std::fs::metadata(path).ok()?;
    signature_from_metadata(meta.is_file(), meta.len(), meta.modified())
}

struct CatalogController {
    runtime: Arc<SpeechRuntime>,
    mirrors: BTreeMap<SpeechModel, String>,
    devices: Arc<dyn Fn() -> Vec<ComputeDevice> + Send + Sync>,
    device_selection: Option<DeviceSelection>,
    specs: Arc<dyn Fn(SpeechModel) -> SpeechModelSpec + Send + Sync>,
    verified_cache: Mutex<BTreeMap<SpeechModel, VerifiedCacheEntry>>,
}

impl CatalogController {
    fn cache_matches(
        entry: &VerifiedCacheEntry,
        path: &Path,
        sig: &FileSignature,
        expected_bytes: u64,
        expected_sha256: &str,
    ) -> bool {
        entry.path == path
            && entry.sig == *sig
            && entry.sig.len == expected_bytes
            && entry.sha256.eq_ignore_ascii_case(expected_sha256)
    }

    fn scan_folder(
        &self,
        files: &DataDir,
        configured_folder: &str,
    ) -> BTreeMap<SpeechModel, ModelInstallState> {
        self.scan_folder_with(
            files,
            configured_folder,
            observe_regular_file,
            speech_runtime::verify_file,
        )
    }

    fn scan_folder_with(
        &self,
        files: &DataDir,
        configured_folder: &str,
        observe: impl Fn(&Path) -> Option<FileSignature>,
        verify: impl Fn(&Path, u64, &str) -> ModelInstallState,
    ) -> BTreeMap<SpeechModel, ModelInstallState> {
        SpeechModel::ALL
            .into_iter()
            .map(|model| {
                let rel = store::model_path_for_in(configured_folder, model);
                let path = files.root().join(rel);
                let spec = (self.specs)(model);
                let state = self.verify_model_with(
                    model,
                    &path,
                    spec.bytes,
                    &spec.sha256,
                    &observe,
                    &verify,
                );
                (model, state)
            })
            .collect()
    }

    fn verify_model_with(
        &self,
        model: SpeechModel,
        path: &Path,
        expected_bytes: u64,
        expected_sha256: &str,
        observe: &impl Fn(&Path) -> Option<FileSignature>,
        verify: &impl Fn(&Path, u64, &str) -> ModelInstallState,
    ) -> ModelInstallState {
        let before = observe(path);
        if let Some(sig) = before.as_ref()
            && lock(&self.verified_cache).get(&model).is_some_and(|entry| {
                Self::cache_matches(entry, path, sig, expected_bytes, expected_sha256)
            })
        {
            return ModelInstallState::Verified;
        }
        let state = verify(path, expected_bytes, expected_sha256);
        let after = (state == ModelInstallState::Verified)
            .then(|| observe(path))
            .flatten();
        let mut cache = lock(&self.verified_cache);
        match (before, after) {
            (Some(b), Some(a)) if b == a && a.len == expected_bytes => {
                let _prev = cache.insert(
                    model,
                    VerifiedCacheEntry {
                        path: path.to_path_buf(),
                        sig: a,
                        sha256: expected_sha256.to_ascii_lowercase(),
                    },
                );
            }
            _ => {
                let _removed = cache.remove(&model);
            }
        }
        state
    }

    fn evict_promoted(&self, model: SpeechModel, path: &Path, active: bool) {
        let mut cache = lock(&self.verified_cache);
        if active || cache.get(&model).is_some_and(|entry| entry.path == path) {
            let _removed = cache.remove(&model);
        }
    }

    fn source_for(&self, model: SpeechModel) -> Source {
        let spec = (self.specs)(model);
        match self.mirrors.get(&model) {
            Some(url) => spec.source_with_url(url.clone()),
            None => spec.source(),
        }
    }

    fn resolve(&self, files: &DataDir, requested: Option<SpeechModel>) -> CatalogResolution {
        let configured_folder = settings::load(files).model_folder;
        let install_state = self.scan_folder(files, &configured_folder);
        let installed: Vec<SpeechModel> = SpeechModel::ALL
            .into_iter()
            .filter(|m| install_state.get(m) == Some(&ModelInstallState::Verified))
            .collect();
        let devices = (self.devices)();
        let backend = speech_runtime::qualify_backend(self.device_selection.as_ref(), &devices);
        let effective = select_model(
            requested,
            &SelectionContext {
                installed,
                backend,
                language: LanguageSupport::ParakeetEuropean,
            },
        );
        let rel = store::model_path_for_in(&configured_folder, effective);
        let path = files.root().join(rel);
        let verified = install_state.get(&effective) == Some(&ModelInstallState::Verified);
        let source = self.source_for(effective);
        CatalogResolution {
            effective,
            path,
            verified,
            install_state,
            source,
        }
    }
}

/// Test-boundary callback invoked when a model file is loaded in
/// [`CatalogTestEnv`].
#[doc(hidden)]
pub type CatalogLoadHook =
    Arc<dyn Fn(&Path, Option<&ComputeDevice>) -> Result<String, PortError> + Send + Sync>;

type DevicesFn = Arc<dyn Fn() -> Vec<ComputeDevice> + Send + Sync>;
type SpecsFn = Arc<dyn Fn(SpeechModel) -> SpeechModelSpec + Send + Sync>;

struct OpenEnv {
    devices: DevicesFn,
    specs: SpecsFn,
    downloader: Box<dyn Downloader + Send + Sync>,
    loader: Option<Arc<dyn NativeLoader>>,
}

struct OpenRuntime {
    transcriber: Box<dyn Transcriber + Send + Sync>,
    catalog: Option<CatalogController>,
    initial_status: PublishedModelStatus,
    download_source: Option<Source>,
}

/// Test-boundary hooks for exercising [`ModelSource::Catalog`] without
/// full-size GGUF files or GPU hardware.
#[doc(hidden)]
pub struct CatalogTestEnv {
    /// Synthetic compute device registry used for both backend policy
    /// qualification and explicit [`DeviceSelection`] resolution.
    pub devices: Vec<ComputeDevice>,
    /// Synthetic `(bytes, sha256)` overrides per catalog model (preserving
    /// catalog URLs and `EngineConfig::catalog_mirrors` URL override rules).
    pub artifact_digests: BTreeMap<SpeechModel, (u64, String)>,
    /// Downloader adapter used for catalog downloads.
    pub downloader: Box<dyn Downloader + Send + Sync>,
    /// Hook invoked when the runtime loads a model file, receiving
    /// `(path, resolved_device)` and returning the backend name or an error.
    pub on_load: CatalogLoadHook,
    /// Hook invoked when a loaded native session is dropped/released.
    pub on_drop: Arc<dyn Fn() + Send + Sync>,
}

struct TestLoadedSession {
    backend: String,
    on_drop: Arc<dyn Fn() + Send + Sync>,
}

impl Drop for TestLoadedSession {
    fn drop(&mut self) {
        (self.on_drop)();
    }
}

impl LoadedSession for TestLoadedSession {
    fn run(
        &mut self,
        _samples: &[f32],
        _options: &transcribe_cpp::RunOptions,
    ) -> Result<transcribe_cpp::Transcript, PortError> {
        Ok(transcribe_cpp::Transcript {
            text: "ok".to_string(),
            segments: vec![transcribe_cpp::Segment {
                t0_ms: 0,
                t1_ms: 500,
                text: "ok".to_string(),
                ..transcribe_cpp::Segment::default()
            }],
            ..transcribe_cpp::Transcript::default()
        })
    }

    fn backend(&self) -> &str {
        &self.backend
    }
}

struct TestNativeLoader {
    devices: Vec<ComputeDevice>,
    on_load: CatalogLoadHook,
    on_drop: Arc<dyn Fn() + Send + Sync>,
}

impl NativeLoader for TestNativeLoader {
    fn load(
        &self,
        path: &Path,
        selection: Option<&DeviceSelection>,
    ) -> Result<Box<dyn LoadedSession>, PortError> {
        let resolved = match selection {
            Some(sel) => {
                let idx = speech_runtime::resolve_device_index(sel, &self.devices)?;
                self.devices.get(idx)
            }
            None => speech_runtime::default_device(&self.devices),
        };
        let backend = (self.on_load)(path, resolved)?;
        Ok(Box::new(TestLoadedSession {
            backend,
            on_drop: Arc::clone(&self.on_drop),
        }))
    }
}

/// Runs each job on a thread of its own.
struct Jobs(Weak<Inner>);

impl Jobs {
    fn send_with(
        &self,
        job: Job,
        spawn: impl FnOnce(
            std::thread::Builder,
            Box<dyn FnOnce() + Send>,
        ) -> std::io::Result<std::thread::JoinHandle<()>>,
    ) -> Result<(), PortError> {
        let inner = self.0.upgrade().ok_or(fail("the engine has shut down"))?;
        // Only ever called, and `shut` only ever set, with the session lock
        // held: no job starts once shutdown has begun.
        if inner.shut.load(Ordering::SeqCst) {
            return Err(fail("the engine has shut down"));
        }
        let mut speech = job
            .uses_speech_model()
            .then(|| SpeechJobGuard::new(Arc::clone(&inner)));
        let thread = std::thread::Builder::new().name("scriber-job".to_string());
        let _job = spawn(
            thread,
            Box::new(move || {
                let ports = inner.ports();
                let progress = |bytes| {
                    let mut session = lock(&inner.session);
                    let snapshot = session.dictation.progress(bytes, &ports);
                    (inner.events)(Event::State(snapshot));
                    inner.condvar.notify_all();
                };
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    job.run(&ports, &progress)
                }))
                .unwrap_or_else(|_| job.failed("the worker panicked"));
                if let Some(guard) = speech.as_mut() {
                    guard.finish();
                }
                let mut session = lock(&inner.session);
                if let Some((dl_model, dl_target)) = outcome.promoted_download() {
                    inner.record_catalog_promotion(dl_model, dl_target);
                }
                let snapshot = session.dictation.complete(outcome, &ports);
                (inner.events)(Event::State(snapshot));
                inner.condvar.notify_all();
                let should_release_stale = inner.take_ready_stale_release(&mut session);
                drop(session);
                if should_release_stale {
                    inner.release_stale_catalog_context();
                }
            }),
        )
        .map_err(fail)?;
        Ok(())
    }
}

impl JobQueue for Jobs {
    fn send(&self, job: Job) -> Result<(), PortError> {
        self.send_with(job, std::thread::Builder::spawn)
    }
}

/// The dictation state and synchronous speech-model lifecycle reservations
/// protected by one session mutex.
#[derive(Default)]
struct Session {
    dictation: Dictation,
    /// Number of in-flight [`Engine::load_model`] calls holding a load
    /// reservation.
    active_loads: usize,
    /// True while an [`Engine::unload_model`] call holds the release
    /// reservation.
    releasing: bool,
    /// True while an [`Engine::set_settings`] transition holds the per-engine
    /// switch reservation across save, release and retarget.
    switching: bool,
    /// True when a same-model `model_folder` change occurred while busy and
    /// the retained old context should be released as soon as admitted work
    /// drains.
    pending_stale_release: bool,
}

#[derive(Clone, Copy)]
enum LibraryMode {
    Off,
    On { summaries: bool },
}

impl LibraryMode {
    const fn is_on(self) -> bool {
        matches!(self, Self::On { .. })
    }
}

struct Inner {
    session: Mutex<Session>,
    /// Notified after every job's report, lifecycle reservation completion,
    /// and shutdown, with `session` held.
    condvar: Condvar,
    adapters: Adapters,
    files: DataDir,
    clipboard: Arc<dyn Clipboard + Send + Sync>,
    events: Arc<dyn Fn(Event) + Send + Sync>,
    queue: Jobs,
    /// Set (with `session` held) by [`Engine::shutdown`].
    shut: AtomicBool,
    /// Number of admitted `Warm` / `Segment` jobs whose backend work has not
    /// yet finished. Updated atomically so queue admission under `session` and
    /// spawn-failure/unwind cleanup never relock `session`.
    speech_jobs: AtomicUsize,
    /// Whether this engine was opened with [`ModelSource::Catalog`].
    can_download: bool,
    /// Whether [`Engine::model_status`] reads identity and missing path from
    /// `published_status` directly (true for `Engine::open` Catalog/Local,
    /// false for `Engine::with_adapters` where the injected transcriber stays
    /// authoritative).
    is_runtime_managed: bool,
    /// Callback-safe published model status, independent of `session` and
    /// backend context locks.
    published_status: Mutex<PublishedModelStatus>,
    /// Active catalog controller when opened with [`ModelSource::Catalog`].
    catalog: Option<CatalogController>,
    /// Recording library mode (off, or on with optional summary jobs).
    library: LibraryMode,
    /// Opens the glossary in the text editor.
    editor: TextEditor,
    /// The Ollama server, for listing its models.
    ollama_url: String,
    /// Base URL for Ollama Cloud cleanup requests.
    ollama_cloud_url: String,
    /// In-memory Ollama Cloud API key, protected by its own mutex independent
    /// of `session` so [`Engine::set_ollama_cloud_key`] never blocks on the
    /// session lock or on in-flight HTTP requests.
    ollama_cloud_key: Mutex<Option<String>>,
    /// The model asked when settings.json names none.
    default_model: String,
    /// Keeps the cleanup model loaded while the cleanup setting is on.
    keep_warm: KeepWarm,
    /// The ordinary-word dictionary consulted by context jargon extraction and
    /// vocabulary learning, resolved once at open; `None` leaves those checks
    /// off.
    lexicon: Option<lexicon::WordList>,
}

/// Normalizes an optional Ollama Cloud API key: `None` and blank or
/// whitespace-only strings become `None`, while non-blank strings preserve
/// their exact bytes.
fn normalize_api_key(api_key: Option<String>) -> Option<String> {
    api_key.filter(|key| !key.trim().is_empty())
}

/// Resolves the effective Ollama Cloud base URL (falling back to
/// [`OLLAMA_CLOUD_URL`] when absent or blank) and normalized initial API key.
fn resolve_ollama_cloud(cloud: Option<OllamaCloudConfig>) -> (String, Option<String>) {
    match cloud {
        Some(cloud) => (
            if cloud.url.trim().is_empty() {
                OLLAMA_CLOUD_URL.to_string()
            } else {
                cloud.url
            },
            normalize_api_key(cloud.api_key),
        ),
        None => (OLLAMA_CLOUD_URL.to_string(), None),
    }
}

/// The recorder's split notice for the engine behind `weak`. It runs on the
/// audio thread (for a `StreamRecorder`, the thread that pushes, before the
/// push returns) and only spawns a scriber-split thread, which takes the
/// closed segments into the session and reports the new snapshot. Locking
/// the session on the audio thread could deadlock: Pause holds the lock while
/// `stop` drops the stream, which waits for the audio callback. A failed
/// spawn loses nothing: the closed segment stays in the capture and the next
/// stop hands it over.
fn split_notifier(weak: Weak<Inner>) -> Arc<dyn Fn() + Send + Sync> {
    Arc::new(move || {
        let weak = Weak::clone(&weak);
        let thread = std::thread::Builder::new().name("scriber-split".to_string());
        let _spawned = thread.spawn(move || {
            let Some(inner) = weak.upgrade() else {
                return;
            };
            let ports = inner.ports();
            let mut session = lock(&inner.session);
            if let Some(snapshot) = session.dictation.split(&ports) {
                (inner.events)(Event::State(snapshot));
            }
        });
    })
}

impl Cleaner for Inner {
    fn clean(&self, model: &str, system: &str, request: &str) -> Result<cleanup::Reply, PortError> {
        let effective = if model.is_empty() {
            self.default_model.as_str()
        } else {
            model
        };
        let Some(tag) = effective.strip_prefix(OLLAMA_CLOUD_PREFIX) else {
            return self.adapters.cleaner.clean(model, system, request);
        };
        if tag.trim().is_empty() {
            return Err(PortError(
                "no Ollama Cloud cleanup model is configured".to_string(),
            ));
        }
        let key = lock(&self.ollama_cloud_key).clone();
        let Some(key) = key else {
            return Err(PortError(
                "no Ollama Cloud API key is configured".to_string(),
            ));
        };
        Ollama::cloud_with_url(&self.ollama_cloud_url, tag, CLEANUP_TIMEOUT, &key)
            .clean(tag, system, request)
    }
}

impl Inner {
    fn is_speech_busy(&self, session: &Session) -> bool {
        session.dictation.speech_model_busy()
            || session.active_loads > 0
            || session.releasing
            || self.speech_jobs.load(Ordering::SeqCst) > 0
    }

    fn take_ready_stale_release(&self, session: &mut Session) -> bool {
        if session.pending_stale_release && !self.is_speech_busy(session) {
            session.pending_stale_release = false;
            true
        } else {
            false
        }
    }

    fn release_stale_catalog_context(&self) {
        if let Some(catalog) = &self.catalog {
            let _released = catalog.runtime.unload_if_stale();
        }
    }

    fn record_catalog_promotion(&self, model: SpeechModel, target_rel: &str) {
        let Some(catalog) = &self.catalog else {
            return;
        };
        let abs = self.files.root().join(target_rel);
        let active = catalog.runtime.mark_catalog_verified(model, &abs);
        catalog.evict_promoted(model, &abs, active);
        if active {
            let mut status = lock(&self.published_status);
            let _prev = status
                .catalog_install_state
                .insert(model, ModelInstallState::Verified);
            if status.effective_model == model {
                status.missing_path = None;
            }
        }
    }

    fn ports(&self) -> Ports<'_> {
        let a = &self.adapters;
        let files: &dyn Files = &self.files;
        let ports = Ports::new(
            &*a.recorder,
            &*a.transcriber,
            files,
            &*self.clipboard,
            &self.queue,
            &*a.downloader,
        )
        .with_cleaner(self);
        let ports = match &self.lexicon {
            Some(words) => ports.with_lexicon(words),
            None => ports,
        };
        if let LibraryMode::On { summaries } = self.library {
            ports.with_library(Library {
                clock: &*a.clock,
                encoder: &*a.encoder,
                summarizer: summaries.then_some(&*a.summarizer),
            })
        } else {
            ports
        }
    }
}

/// A `model-log.jsonl` line for one settings write.
#[derive(Serialize)]
struct SettingsLine<'a> {
    event: &'static str,
    requested: &'a str,
    stored: &'a str,
    answered: &'a str,
    dropped: bool,
}

/// A `model-log.jsonl` line when an unrecognized non-empty `speech_model`
/// preference is dropped to Automatic.
#[derive(Serialize)]
struct SpeechModelLine {
    event: &'static str,
    origin: &'static str,
    requested: Option<SpeechModel>,
    effective: SpeechModel,
    outcome: &'static str,
}

/// Writes a safe dropped `speech_model` diagnostic to `model-log.jsonl`
/// without including any raw invalid string.
fn log_dropped_speech_model(files: &dyn Files, origin: &'static str, effective: SpeechModel) {
    let line = SpeechModelLine {
        event: "speech_model",
        origin,
        requested: None,
        effective,
        outcome: "dropped",
    };
    if let Ok(text) = serde_json::to_string(&line) {
        scriber_core::store::log_model(files, &text);
    }
}

/// A phase's [`Phase::Display`] name, as `menubar-log.jsonl` carries it.
fn phase_name(phase: Phase) -> &'static str {
    match phase {
        Phase::Idle => "idle",
        Phase::Ready => "ready",
        Phase::Recording => "recording",
        Phase::Paused => "paused",
        Phase::Transcribing => "transcribing",
        Phase::Finished => "finished",
        Phase::Failed => "failed",
    }
}

/// One dictation session over the real (or given) adapters. Clones share
/// the session; dropping the last one while no job runs drops the adapters.
#[derive(Clone)]
pub struct Engine(Arc<Inner>);

impl Engine {
    /// Opens the session in `config.data_dir` with the real adapters: the
    /// input device the settings choose (the default one when they choose
    /// none; or the config's [`StreamRecorder`] when it has one),
    /// `transcribe-cpp` and HTTPS. A previous session there is recovered: a
    /// finished one with its transcript, an unfinished one failed and waiting
    /// for [`Self::retry`]. Under [`ModelLifecycle::Eager`] (the default), the
    /// model warms up, or for [`ModelSource::Catalog`] downloads first when
    /// missing or invalid, on a job thread; neither waits for the other or for
    /// this call. Under [`ModelLifecycle::Managed`], open recovers once
    /// against the real source without queuing a download or warm-up; the
    /// application owns residency through [`Self::download_model`],
    /// [`Self::load_model`] and [`Self::unload_model`].
    ///
    /// Threading: [`Event::State`] is delivered on the caller's thread with
    /// the session lock held when a method answers a snapshot, and on a job
    /// (or scriber-split) thread with the lock held otherwise, so `events`
    /// must not call engine methods that take the session lock (they would
    /// deadlock); forward the event to a channel instead. [`Self::model_status`]
    /// (which takes neither the session lock nor the backend context mutex and
    /// performs no I/O) and [`Self::set_ollama_cloud_key`] (which takes only
    /// the independent credential lock) are safe to call from `events` (even
    /// during an active decode). [`Event::Level`] is delivered on the audio
    /// thread (for a [`StreamRecorder`], the thread that calls `push`, before
    /// `push` returns) and must return quickly; it must not block on the
    /// pusher.
    ///
    /// ```rust,no_run
    /// use std::sync::Arc;
    ///
    /// use scriber_engine::{Engine, EngineConfig, ModelSource, SpeechModel};
    ///
    /// let mut config = EngineConfig::new("/path/to/data");
    /// config.model = ModelSource::Local {
    ///     model: SpeechModel::WhisperLargeV3Turbo,
    ///     path: "/path/to/whisper-large-v3-turbo-Q8_0.gguf".into(),
    /// };
    /// let engine = Engine::open(config, Arc::new(|_event| {}));
    /// # drop(engine);
    /// ```
    pub fn open(config: EngineConfig, events: Arc<dyn Fn(Event) + Send + Sync>) -> Self {
        Self::open_internal(config, None, events)
    }

    /// Test-boundary entry point exercising the real [`Self::open`] catalog
    /// path with synthetic devices, synthetic verification digests, a fake
    /// downloader and a fake native loader.
    #[doc(hidden)]
    pub fn open_catalog_for_test(
        config: EngineConfig,
        env: CatalogTestEnv,
        events: Arc<dyn Fn(Event) + Send + Sync>,
    ) -> Self {
        Self::open_internal(config, Some(env), events)
    }

    fn build_open_env(test_env: Option<CatalogTestEnv>) -> OpenEnv {
        match test_env {
            Some(env) => {
                let devs = env.devices.clone();
                let devices: DevicesFn = Arc::new(move || devs.clone());
                let digests = env.artifact_digests;
                let specs: SpecsFn = Arc::new(move |model| {
                    let mut spec = model.spec();
                    if let Some((bytes, sha)) = digests.get(&model) {
                        spec.bytes = *bytes;
                        spec.sha256.clone_from(sha);
                    }
                    spec
                });
                let loader: Arc<dyn NativeLoader> = Arc::new(TestNativeLoader {
                    devices: env.devices,
                    on_load: env.on_load,
                    on_drop: env.on_drop,
                });
                OpenEnv {
                    devices,
                    specs,
                    downloader: env.downloader,
                    loader: Some(loader),
                }
            }
            None => OpenEnv {
                devices: Arc::new(speech_runtime::compute_devices),
                specs: Arc::new(SpeechModel::spec),
                downloader: Box::new(HttpDownloader::default()),
                loader: None,
            },
        }
    }

    fn build_open_runtime(
        config: &EngineConfig,
        files: &DataDir,
        requested_model: Option<SpeechModel>,
        devices: DevicesFn,
        specs: SpecsFn,
        loader_opt: Option<Arc<dyn NativeLoader>>,
    ) -> OpenRuntime {
        match &config.model {
            ModelSource::Local { model, path } => {
                let runtime =
                    SpeechRuntime::new(*model, path.clone(), config.device_selection.clone());
                let missing_path = (!path.is_file()).then(|| path.display().to_string());
                OpenRuntime {
                    transcriber: Box::new(runtime),
                    catalog: None,
                    initial_status: PublishedModelStatus {
                        requested_model,
                        effective_model: *model,
                        catalog_install_state: unchecked_catalog_state(),
                        missing_path,
                    },
                    download_source: None,
                }
            }
            ModelSource::Catalog => {
                let placeholder = Arc::new(SpeechRuntime::new_catalog(
                    SpeechModel::WhisperLargeV3Turbo,
                    PathBuf::new(),
                    false,
                    config.device_selection.clone(),
                ));
                let mut controller = CatalogController {
                    runtime: placeholder,
                    mirrors: config.catalog_mirrors.clone(),
                    devices,
                    device_selection: config.device_selection.clone(),
                    specs,
                    verified_cache: Mutex::new(BTreeMap::new()),
                };
                let resolved = controller.resolve(files, requested_model);
                let runtime = Arc::new(match loader_opt {
                    Some(loader) => SpeechRuntime::with_catalog_loader(
                        loader,
                        resolved.effective,
                        resolved.path.clone(),
                        resolved.verified,
                        config.device_selection.clone(),
                    ),
                    None => SpeechRuntime::new_catalog(
                        resolved.effective,
                        resolved.path.clone(),
                        resolved.verified,
                        config.device_selection.clone(),
                    ),
                });
                controller.runtime = Arc::clone(&runtime);
                OpenRuntime {
                    transcriber: Box::new(SharedRuntime(runtime)),
                    catalog: Some(controller),
                    initial_status: PublishedModelStatus {
                        requested_model,
                        effective_model: resolved.effective,
                        catalog_install_state: resolved.install_state,
                        missing_path: (!resolved.verified)
                            .then(|| resolved.path.display().to_string()),
                    },
                    download_source: Some(resolved.source),
                }
            }
        }
    }

    fn open_internal(
        config: EngineConfig,
        test_env: Option<CatalogTestEnv>,
        events: Arc<dyn Fn(Event) + Send + Sync>,
    ) -> Self {
        let files = DataDir::new(config.data_dir.clone());
        let (saved, _) = settings::load_with_speech_model(&files);
        let requested_model = SpeechModel::from_id(&saved.speech_model);
        let env = Self::build_open_env(test_env);
        let open = Self::build_open_runtime(
            &config,
            &files,
            requested_model,
            env.devices,
            env.specs,
            env.loader,
        );

        let data_dir = config.data_dir.clone();
        let ollama_url = config.ollama_url.clone();
        let summary_model = config.summary_model.clone();
        let stream = config.recorder.clone();
        let transcriber = open.transcriber;
        let downloader = env.downloader;
        Self::with_adapters_internal(
            config,
            open.download_source,
            open.catalog,
            Some(open.initial_status),
            move |level| Adapters {
                recorder: match stream {
                    Some(s) => {
                        s.with_level(level);
                        Box::new(s)
                    }
                    None => Box::new(CpalRecorder::new(level)),
                },
                transcriber,
                downloader,
                clock: Box::new(LocalClock),
                encoder: Box::new(Afconvert::new(PathBuf::from(AFCONVERT), data_dir)),
                summarizer: Box::new(Ollama::new(&ollama_url, &summary_model)),
                cleaner: Box::new(Ollama::with_timeout(
                    &ollama_url,
                    &summary_model,
                    CLEANUP_TIMEOUT,
                )),
                warmer: Arc::new(Ollama::with_timeout(
                    &ollama_url,
                    &summary_model,
                    WARM_TIMEOUT,
                )),
            },
            events,
        )
    }

    /// [`Self::open`] over the adapters `make` builds from the level sink it
    /// is given (which reports to `events`). The threading contract is
    /// [`Self::open`]'s: never call session-locking engine methods from
    /// `events` ([`Self::model_status`] is callback-safe). `config.recorder`
    /// is ignored here; supply the recorder in `make`. The injected
    /// transcriber's identity and behavior remain authoritative.
    ///
    /// ```rust,no_run
    /// use std::sync::Arc;
    ///
    /// use scriber_engine::{
    ///     AFCONVERT, Adapters, Afconvert, CpalRecorder, Engine, EngineConfig, HttpDownloader,
    ///     LocalClock, Ollama, SpeechModel, SpeechRuntime,
    /// };
    ///
    /// let engine = Engine::with_adapters(
    ///     EngineConfig::new("/path/to/data"),
    ///     |level| Adapters {
    ///         recorder: Box::new(CpalRecorder::new(level)),
    ///         transcriber: Box::new(SpeechRuntime::new(
    ///             SpeechModel::WhisperLargeV3Turbo,
    ///             "/path/to/whisper-large-v3-turbo-Q8_0.gguf".into(),
    ///             None,
    ///         )),
    ///         downloader: Box::new(HttpDownloader::default()),
    ///         clock: Box::new(LocalClock),
    ///         encoder: Box::new(Afconvert::new(AFCONVERT.into(), "/path/to/data".into())),
    ///         summarizer: Box::new(Ollama::new("http://127.0.0.1:11434", "qwen3.8:27b-mlx")),
    ///         cleaner: Box::new(Ollama::new("http://127.0.0.1:11434", "qwen3.8:27b-mlx")),
    ///         warmer: Arc::new(Ollama::new("http://127.0.0.1:11434", "qwen3.8:27b-mlx")),
    ///     },
    ///     Arc::new(|_event| {}),
    /// );
    /// # drop(engine);
    /// ```
    pub fn with_adapters(
        config: EngineConfig,
        make: impl FnOnce(LevelSink) -> Adapters,
        events: Arc<dyn Fn(Event) + Send + Sync>,
    ) -> Self {
        Self::with_adapters_internal(config, None, None, None, make, events)
    }

    /// Test-boundary variant of [`Self::with_adapters`] supplying a synthetic
    /// verified [`Source`] for fake-downloader completion tests without
    /// production digest overrides.
    #[doc(hidden)]
    pub fn with_adapters_and_source(
        config: EngineConfig,
        source: Source,
        make: impl FnOnce(LevelSink) -> Adapters,
        events: Arc<dyn Fn(Event) + Send + Sync>,
    ) -> Self {
        Self::with_adapters_internal(config, Some(source), None, None, make, events)
    }

    fn initial_catalog_source(
        explicit_source: Option<Source>,
        active: SpeechModel,
        catalog_mirrors: &BTreeMap<SpeechModel, String>,
    ) -> Source {
        explicit_source.unwrap_or_else(|| match catalog_mirrors.get(&active) {
            Some(url) => active.source_with_url(url.clone()),
            None => active.source(),
        })
    }

    fn with_adapters_internal(
        config: EngineConfig,
        explicit_source: Option<Source>,
        catalog: Option<CatalogController>,
        runtime_status: Option<PublishedModelStatus>,
        make: impl FnOnce(LevelSink) -> Adapters,
        events: Arc<dyn Fn(Event) + Send + Sync>,
    ) -> Self {
        let adapters = make(level_sink(Arc::clone(&events)));
        let EngineConfig {
            data_dir,
            model,
            catalog_mirrors,
            device_selection: _,
            model_lifecycle,
            clipboard,
            library,
            library_summaries,
            ollama_url,
            ollama_cloud,
            summary_model,
            editor,
            keep_warm_every,
            recorder: _,
            lexicon,
            vocabulary_order,
        } = config;
        let can_download = matches!(model, ModelSource::Catalog);
        let is_runtime_managed = runtime_status.is_some();
        let files = DataDir::new(data_dir);
        let (saved, speech_input) = settings::load_with_speech_model(&files);
        let published = runtime_status.unwrap_or_else(|| PublishedModelStatus {
            requested_model: SpeechModel::from_id(&saved.speech_model),
            effective_model: adapters.transcriber.active_model(),
            catalog_install_state: unchecked_catalog_state(),
            missing_path: None,
        });
        let (ollama_cloud_url, ollama_cloud_key) = resolve_ollama_cloud(ollama_cloud);
        let lexicon = match lexicon {
            LexiconSource::Bundled => Some(lexicon::WordList::bundled()),
            LexiconSource::File(path) => lexicon::WordList::load(&path),
            LexiconSource::None => None,
        };
        let keep_warm = KeepWarm::start(Arc::clone(&adapters.warmer), keep_warm_every);
        let clipboard = clipboard.unwrap_or_else(|| Arc::new(NoClipboard));
        let library_mode = if library {
            LibraryMode::On {
                summaries: library_summaries,
            }
        } else {
            LibraryMode::Off
        };
        let inner = Arc::new_cyclic(|weak| Inner {
            session: Mutex::default(),
            condvar: Condvar::new(),
            adapters,
            files,
            clipboard,
            events,
            queue: Jobs(Weak::clone(weak)),
            shut: AtomicBool::new(false),
            speech_jobs: AtomicUsize::new(0),
            can_download,
            is_runtime_managed,
            published_status: Mutex::new(published),
            catalog,
            library: library_mode,
            editor: TextEditor::new(editor),
            ollama_url,
            ollama_cloud_url,
            ollama_cloud_key: Mutex::new(ollama_cloud_key),
            default_model: summary_model,
            keep_warm,
            lexicon,
        });
        inner
            .adapters
            .recorder
            .on_split(split_notifier(Arc::downgrade(&inner)));
        let ports = inner.ports();
        // Launched with the lock held, so a job it queues cannot record its
        // outcome in the placeholder session.
        let mut guard = lock(&inner.session);
        let active = inner.adapters.transcriber.active_model();
        if speech_input == settings::SpeechModelInput::Dropped {
            log_dropped_speech_model(&inner.files, "startup", active);
        }
        guard.dictation = match (model_lifecycle, model) {
            (ModelLifecycle::Eager, ModelSource::Local { .. }) => Dictation::launch_local(&ports),
            (ModelLifecycle::Eager, ModelSource::Catalog) => Dictation::launch_from(
                Self::initial_catalog_source(explicit_source, active, &catalog_mirrors),
                &ports,
            ),
            (ModelLifecycle::Managed, ModelSource::Local { .. }) => {
                Dictation::launch_managed_local(&ports)
            }
            (ModelLifecycle::Managed, ModelSource::Catalog) => Dictation::launch_managed_from(
                Self::initial_catalog_source(explicit_source, active, &catalog_mirrors),
                &ports,
            ),
        }
        .with_vocabulary_order(vocabulary_order, &ports);
        drop(guard);
        let engine = Self(inner);
        engine.0.keep_warm.refresh(|| engine.settings());
        engine
    }

    /// The session as it stands.
    #[must_use]
    pub fn state(&self) -> Snapshot {
        lock(&self.0.session).dictation.snapshot(&self.0.ports())
    }

    /// Identity, catalog verification, presence, residency and download
    /// capability of the speech model. Takes neither the session lock nor the
    /// backend context mutex, and performs no I/O for [`Self::open`] engines,
    /// so it is safe to call from an [`Event::State`] callback (even during an
    /// active decode) and after [`Self::shutdown`].
    #[must_use]
    pub fn model_status(&self) -> ModelStatus {
        let published = lock(&self.0.published_status).clone();
        let (effective_model, missing_path) = if self.0.is_runtime_managed {
            (published.effective_model, published.missing_path)
        } else {
            (
                self.0.adapters.transcriber.active_model(),
                self.0.adapters.transcriber.missing_model(),
            )
        };
        ModelStatus {
            requested_model: published.requested_model,
            effective_model,
            catalog_install_state: published.catalog_install_state,
            missing_path,
            loaded: self.0.adapters.transcriber.is_loaded(),
            can_download: self.0.can_download,
        }
    }

    /// Waits while an [`Self::unload_model`] or [`Self::set_settings`] switch
    /// reservation is in progress unless shutdown intervenes, then refuses
    /// [`EngineError::ShutDown`] if shut down.
    fn wait_through_release<'a>(
        &self,
        mut session: MutexGuard<'a, Session>,
    ) -> Result<MutexGuard<'a, Session>, EngineError> {
        while session.releasing || session.switching {
            self.refuse_if_shut()?;
            session = self
                .0
                .condvar
                .wait(session)
                .unwrap_or_else(PoisonError::into_inner);
        }
        self.refuse_if_shut()?;
        Ok(session)
    }

    /// Synchronously loads the speech model into memory on the calling thread,
    /// waiting through any in-progress [`Self::unload_model`] release first.
    /// Concurrent loads share a single context initialization, and a failed
    /// load leaves the model unloaded so a subsequent call can retry.
    ///
    /// # Errors
    ///
    /// [`EngineError::ShutDown`]: the engine has shut down (before or during
    /// the load); [`EngineError::Refused`] with [`DictationError::ModelMissing`]:
    /// a download is in progress or the model file is missing;
    /// [`EngineError::Failed`]: the file is present but the backend failed to
    /// initialize it.
    pub fn load_model(&self) -> Result<(), EngineError> {
        let ports = self.0.ports();
        let mut session = self.wait_through_release(lock(&self.0.session))?;
        session.dictation.ensure_model_installed(&ports)?;
        session.active_loads = session.active_loads.saturating_add(1);
        let load_guard = LoadGuard(Arc::clone(&self.0));
        drop(session);
        let result = self.0.adapters.transcriber.warm();
        drop(load_guard);
        match result {
            Ok(()) => Ok(()),
            Err(err) => {
                let after = lock(&self.0.session);
                self.refuse_if_shut()?;
                after.dictation.ensure_model_installed(&ports)?;
                Err(EngineError::Failed(err.to_string()))
            }
        }
    }

    /// Synchronously and reversibly releases the resident speech model from
    /// memory on the calling thread, returning whether a loaded context was
    /// freed. Waits through any already-reserved release and rechecks
    /// admissibility on wakeup.
    ///
    /// # Errors
    ///
    /// [`EngineError::ShutDown`]: the engine has shut down;
    /// [`EngineError::ModelBusy`]: a recording, pause, transcription, model
    /// download, explicit load or outstanding speech job (`Warm`/`Segment`,
    /// including obsolete jobs after [`Self::discard`]) is in progress.
    pub fn unload_model(&self) -> Result<bool, EngineError> {
        let mut session = self.wait_through_release(lock(&self.0.session))?;
        if session.dictation.speech_model_busy()
            || session.active_loads > 0
            || self.0.speech_jobs.load(Ordering::SeqCst) > 0
        {
            return Err(EngineError::ModelBusy);
        }
        session.releasing = true;
        let release_guard = ReleaseGuard(Arc::clone(&self.0));
        drop(session);
        let freed = self.0.adapters.transcriber.release();
        drop(release_guard);
        Ok(freed)
    }

    /// Enforces speech-model lifecycle reservations before mutating the
    /// session or starting capture/downloads.
    fn gate_action(
        session: &Session,
        action: Action,
        ports: &Ports<'_>,
    ) -> Result<(), EngineError> {
        match action {
            Action::Record | Action::Resume | Action::Retry => {
                if session.releasing || session.switching {
                    return Err(EngineError::ModelBusy);
                }
            }
            Action::DownloadModel => {
                let _source = session.dictation.download_source_ready(ports)?;
                if session.releasing || session.switching || session.active_loads > 0 {
                    return Err(EngineError::ModelBusy);
                }
            }
            Action::New
            | Action::Pause
            | Action::Done
            | Action::Discard
            | Action::Copy
            | Action::Accept
            | Action::UndoLearn => {}
        }
        Ok(())
    }

    /// Applies `action` with the session lock already held, enforcing
    /// lifecycle reservations first.
    fn apply_locked(
        session: &mut Session,
        action: Action,
        text: &str,
        ports: &Ports<'_>,
    ) -> Result<Snapshot, EngineError> {
        Self::gate_action(session, action, ports)?;
        session
            .dictation
            .apply(action, text, ports)
            .map_err(EngineError::from)
    }

    /// Runs one action (`text` is the edited transcript for
    /// [`Action::Copy`]) and answers with the new snapshot.
    ///
    /// # Errors
    ///
    /// [`EngineError::Refused`]: the action is not allowed now;
    /// [`EngineError::ModelBusy`]: a speech-model load or release reservation
    /// blocks this action; [`EngineError::ShutDown`]: the engine has shut down.
    pub fn act(&self, action: Action, text: &str) -> Result<Snapshot, EngineError> {
        let ports = self.0.ports();
        let mut session = lock(&self.0.session);
        self.refuse_if_shut()?;
        let snapshot = Self::apply_locked(&mut session, action, text, &ports)?;
        (self.0.events)(Event::State(snapshot.clone()));
        let should_release_stale = self.0.take_ready_stale_release(&mut session);
        drop(session);
        if should_release_stale {
            self.0.release_stale_catalog_context();
        }
        Ok(snapshot)
    }

    /// [`EngineError::ShutDown`] once [`Self::shutdown`] has run; call with
    /// the session lock held.
    fn refuse_if_shut(&self) -> Result<(), EngineError> {
        if self.0.shut.load(Ordering::SeqCst) {
            Err(EngineError::ShutDown)
        } else {
            Ok(())
        }
    }

    /// Starts recording: from idle or finished, a new session first (which
    /// deletes the last one); from ready, at once. A failed session is never
    /// wiped: [`Self::retry`] or [`Self::discard`] it first. Under
    /// [`ModelLifecycle::Managed`], model readiness is checked before starting
    /// a new session so an `Idle` or `Finished` session is preserved on
    /// refusal.
    ///
    /// # Errors
    ///
    /// [`EngineError::Refused`]: recording, paused, transcribing or failed;
    /// the model is missing or (in managed mode) not loaded; the microphone
    /// fails (the session is then ready). [`EngineError::ModelBusy`]: a model
    /// release is in progress. [`EngineError::ShutDown`]: the engine has shut
    /// down.
    pub fn record(&self) -> Result<Snapshot, EngineError> {
        let ports = self.0.ports();
        let mut session = lock(&self.0.session);
        self.refuse_if_shut()?;
        self.record_locked(&mut session, &ports)
    }

    /// [`Self::record`]'s body with the session lock already held: from
    /// `idle` or `finished`, a new session first (which deletes the last
    /// one), then Record. Shared with [`Self::toggle`].
    fn record_locked(
        &self,
        session: &mut Session,
        ports: &Ports<'_>,
    ) -> Result<Snapshot, EngineError> {
        Self::gate_action(session, Action::Record, ports)?;
        match session.dictation.snapshot(ports).phase {
            Phase::Idle | Phase::Finished => {
                if session.dictation.lifecycle() == ModelLifecycle::Managed {
                    session.dictation.ensure_managed_speech_ready(ports)?;
                }
                let _ready = session.dictation.apply(Action::New, "", ports)?;
            }
            Phase::Ready
            | Phase::Recording
            | Phase::Paused
            | Phase::Transcribing
            | Phase::Failed => {}
        }
        let snapshot = session.dictation.apply(Action::Record, "", ports)?;
        (self.0.events)(Event::State(snapshot.clone()));
        Ok(snapshot)
    }

    /// The menu bar's toggle: one press of the global shortcut, decided by
    /// [`menubar::toggle`] from the phase the session lock shows.
    ///
    /// A `record` press calls [`Self::record_locked`]; an `act` press sends
    /// its action (`done` or `resume`); `nothing` answers the snapshot
    /// unchanged. Every press writes one `menubar-log.jsonl` line, and a
    /// successful one is delivered as [`Event::State`].
    ///
    /// # Errors
    ///
    /// Whatever the session answers ([`EngineError::Refused`] included);
    /// [`EngineError::ShutDown`] once [`Self::shutdown`] has run, in every
    /// phase, because the check comes before the phase is read.
    pub fn toggle(&self) -> Result<Snapshot, EngineError> {
        let ports = self.0.ports();
        let mut session = lock(&self.0.session);
        let shut = self.refuse_if_shut();
        let phase = session.dictation.snapshot(&ports).phase;
        let toggle = menubar::toggle(phase);
        // A press after shutdown still logs its failure: the check comes
        // before the phase is read, in every phase, `nothing` included.
        let result = match shut {
            Err(e) => Err(e),
            Ok(()) => match toggle {
                menubar::Toggle::Record => self.record_locked(&mut session, &ports),
                menubar::Toggle::Act(action) => {
                    Self::apply_locked(&mut session, action, "", &ports)
                }
                menubar::Toggle::Nothing => Ok(session.dictation.snapshot(&ports)),
            },
        };
        let error: Option<String> = match &result {
            Ok(_) => None,
            Err(e) => Some(e.to_string()),
        };
        let (outcome, success) = match &result {
            Ok(snapshot) => (
                if toggle == menubar::Toggle::Nothing {
                    "nothing"
                } else {
                    "ok"
                },
                Some(snapshot.phase),
            ),
            Err(EngineError::Refused(_)) => ("refused", None),
            Err(_) => ("failed", None),
        };
        let action = match toggle {
            menubar::Toggle::Act(Action::Done) => Some("done"),
            menubar::Toggle::Act(Action::Resume) => Some("resume"),
            menubar::Toggle::Act(_) | menubar::Toggle::Record | menubar::Toggle::Nothing => None,
        };
        self.log_menubar(&menubar::Log::Toggle {
            phase: phase_name(phase),
            toggle: match toggle {
                menubar::Toggle::Record => "record",
                menubar::Toggle::Act(_) => "act",
                menubar::Toggle::Nothing => "nothing",
            },
            action,
            outcome,
            error: error.as_deref(),
            phase_after: phase_name(success.unwrap_or(phase)),
        });
        if let Ok(snapshot) = &result {
            (self.0.events)(Event::State(snapshot.clone()));
        }
        result
    }

    /// The menu bar's pause key: one press of the pause shortcut, decided by
    /// [`menubar::pause`] from the phase the session lock shows.
    ///
    /// While recording it sends [`Action::Pause`], while paused it resumes,
    /// and in every other phase it does nothing. Unlike [`Self::pause`],
    /// which sends [`Action::Pause`] unconditionally and is refused outside
    /// recording, `press_pause` is the phase-decided menu-bar gesture. Every
    /// press writes one `menubar-log.jsonl` line, and a successful one is
    /// delivered as [`Event::State`].
    ///
    /// # Errors
    ///
    /// Whatever the session answers ([`EngineError::Refused`] included);
    /// [`EngineError::ShutDown`] once [`Self::shutdown`] has run, in every
    /// phase, because the check comes before the phase is read.
    pub fn press_pause(&self) -> Result<Snapshot, EngineError> {
        let ports = self.0.ports();
        let mut session = lock(&self.0.session);
        let shut = self.refuse_if_shut();
        let phase = session.dictation.snapshot(&ports).phase;
        let pause = menubar::pause(phase);
        // A press after shutdown still logs its failure: the check comes
        // before the phase is read, in every phase, `nothing` included.
        let result = match shut {
            Err(e) => Err(e),
            Ok(()) => match pause {
                menubar::Toggle::Act(action) => {
                    Self::apply_locked(&mut session, action, "", &ports)
                }
                menubar::Toggle::Record | menubar::Toggle::Nothing => {
                    Ok(session.dictation.snapshot(&ports))
                }
            },
        };
        let error: Option<String> = match &result {
            Ok(_) => None,
            Err(e) => Some(e.to_string()),
        };
        let (outcome, success) = match &result {
            Ok(snapshot) => (
                if pause == menubar::Toggle::Nothing {
                    "nothing"
                } else {
                    "ok"
                },
                Some(snapshot.phase),
            ),
            Err(EngineError::Refused(_)) => ("refused", None),
            Err(_) => ("failed", None),
        };
        let action = match pause {
            menubar::Toggle::Act(Action::Pause) => Some("pause"),
            menubar::Toggle::Act(Action::Resume) => Some("resume"),
            menubar::Toggle::Act(_) | menubar::Toggle::Record | menubar::Toggle::Nothing => None,
        };
        self.log_menubar(&menubar::Log::Pause {
            phase: phase_name(phase),
            action,
            outcome,
            error: error.as_deref(),
            phase_after: phase_name(success.unwrap_or(phase)),
        });
        if let Ok(snapshot) = &result {
            (self.0.events)(Event::State(snapshot.clone()));
        }
        result
    }

    /// The accelerator the global-shortcut plugin takes, from the saved
    /// `toggle_shortcut`: `Alt+Super+KeyD` for the default. Never `None`,
    /// because [`settings::load`] keeps only a value `menubar::accelerator`
    /// accepts. Takes the session lock (with `settings`), so it is never
    /// called from the events callback.
    #[must_use]
    pub fn toggle_accelerator(&self) -> String {
        menubar::accelerator_or_default(&self.settings().toggle_shortcut)
    }

    /// The accelerator the global-shortcut plugin takes for the pause key,
    /// from the saved `pause_shortcut`: `Some("Alt+Super+KeyP")` for the
    /// default, and `None` for `""` (no second shortcut registered). Takes no
    /// session lock, so it is safe in the settings command.
    #[must_use]
    pub fn pause_accelerator(&self) -> Option<String> {
        menubar::accelerator(&self.settings().pause_shortcut)
    }

    /// Writes one `menubar-log.jsonl` line, best effort, in the shape of the
    /// `model-log.jsonl` write. Takes no lock.
    pub fn log_menubar(&self, event: &menubar::Log<'_>) {
        if let Ok(text) = serde_json::to_string(event) {
            scriber_core::store::log_menubar(&self.0.files, &text);
        }
    }

    /// Pauses: the segment so far starts transcribing.
    ///
    /// # Errors
    ///
    /// [`EngineError::Refused`] unless recording.
    pub fn pause(&self) -> Result<Snapshot, EngineError> {
        self.act(Action::Pause, "")
    }

    /// Resumes recording another segment.
    ///
    /// # Errors
    ///
    /// [`EngineError::Refused`] unless paused, or the microphone fails.
    pub fn resume(&self) -> Result<Snapshot, EngineError> {
        self.act(Action::Resume, "")
    }

    /// Stops: the session transcribes; [`Self::wait`] for its text.
    ///
    /// # Errors
    ///
    /// [`EngineError::Refused`] unless recording or paused.
    pub fn stop(&self) -> Result<Snapshot, EngineError> {
        self.act(Action::Done, "")
    }

    /// Throws the session away and starts an empty one. The embedder's
    /// conversation turns are kept; [`Self::clear_context`] forgets them.
    ///
    /// # Errors
    ///
    /// [`EngineError::Refused`] while idle or transcribing.
    pub fn discard(&self) -> Result<Snapshot, EngineError> {
        self.act(Action::Discard, "")
    }

    /// Replaces priority-ordered embedder-ranked vocabulary entries; legal in
    /// every phase, even after [`Self::shutdown`]. Changes no revision, emits
    /// no [`Event::State`] and writes no files or logs. Passing an empty list
    /// activates an empty ranked override that omits the user glossary; call
    /// [`Self::clear_ranked_terms`] to restore standalone Scriber's default
    /// glossary policy.
    pub fn set_ranked_terms(&self, terms: Vec<RankedTerm>) {
        lock(&self.0.session).dictation.set_ranked_terms(terms);
    }

    /// Clears the embedder-ranked vocabulary override, restoring standalone
    /// Scriber's default glossary policy without changing session state,
    /// revision, events, files or logs. Legal in every phase, even after
    /// [`Self::shutdown`].
    pub fn clear_ranked_terms(&self) {
        lock(&self.0.session).dictation.clear_ranked_terms();
    }

    /// Extracts up to `max` conversation jargon terms from `turns` using the
    /// ordinary-word dictionary resolved once when this engine was opened
    /// (`EngineConfig::lexicon`). Takes no session lock and works in every
    /// phase, including after [`Self::shutdown`].
    #[must_use]
    pub fn extract_terms(&self, turns: &[String], max: usize) -> Vec<String> {
        use scriber_core::ports::Lexicon as _;
        match &self.0.lexicon {
            Some(words) => {
                let is_word = |word: &str| words.is_word(word);
                context::terms(turns, Some(&is_word), max)
            }
            None => context::terms(turns, None, max),
        }
    }

    /// Replaces the embedder's conversation turns with `turns`, oldest first
    /// and newest last. They are per-conversation: they survive New and
    /// Discard, and only this and [`Self::clear_context`] change them. Legal
    /// in every phase, after [`Self::shutdown`] too; delivers no
    /// [`Event::State`], bumps no revision and writes no log line.
    pub fn set_context(&self, turns: Vec<String>) {
        lock(&self.0.session).dictation.set_context(turns);
    }

    /// Forgets the embedder's conversation turns, so the next recording's
    /// cleanup glossary holds the user's terms alone. Like
    /// [`Self::set_context`], it changes nothing else and is legal in every
    /// phase.
    pub fn clear_context(&self) {
        lock(&self.0.session).dictation.clear_context();
    }

    /// Transcribes a failed session's failed segments again.
    ///
    /// # Errors
    ///
    /// [`EngineError::Refused`] unless failed.
    pub fn retry(&self) -> Result<Snapshot, EngineError> {
        self.act(Action::Retry, "")
    }

    /// Downloads the model again after a failed download.
    ///
    /// # Errors
    ///
    /// [`EngineError::Refused`]: the model is a local file, installed, or
    /// already downloading.
    pub fn download_model(&self) -> Result<Snapshot, EngineError> {
        self.act(Action::DownloadModel, "")
    }

    /// Waits up to `timeout` for a stopped session's transcript. With the
    /// cleanup setting on, the wait includes the cleanup call, which may take
    /// up to [`CLEANUP_TIMEOUT`].
    ///
    /// # Errors
    ///
    /// [`EngineError::Failed`] with the session's error;
    /// [`EngineError::Timeout`]; [`EngineError::NotStopped`] while idle,
    /// ready, recording or paused; [`EngineError::ShutDown`] when called
    /// after [`Self::shutdown`] (a waiter already blocked when it runs keeps
    /// waiting for the transcription in flight or its timeout).
    pub fn wait(&self, timeout: Duration) -> Result<String, EngineError> {
        let deadline = Instant::now().checked_add(timeout);
        let ports = self.0.ports();
        let mut session = lock(&self.0.session);
        self.refuse_if_shut()?;
        loop {
            let snapshot = session.dictation.snapshot(&ports);
            match snapshot.phase {
                Phase::Finished => return Ok(snapshot.text),
                Phase::Failed => {
                    return Err(EngineError::Failed(snapshot.error.unwrap_or_default()));
                }
                Phase::Idle | Phase::Ready | Phase::Recording | Phase::Paused => {
                    return Err(EngineError::NotStopped);
                }
                Phase::Transcribing => {}
            }
            let now = Instant::now();
            let left = deadline.map_or(Duration::MAX, |d| d.saturating_duration_since(now));
            if left.is_zero() {
                return Err(EngineError::Timeout);
            }
            let waited = self.0.condvar.wait_timeout(session, left);
            session = waited.unwrap_or_else(PoisonError::into_inner).0;
        }
    }

    /// [`Self::stop`], then [`Self::wait`]: the primary path is
    /// [`Self::record`] then this. With the cleanup setting on, the wait
    /// includes the cleanup call, up to [`CLEANUP_TIMEOUT`].
    ///
    /// # Errors
    ///
    /// Either call's.
    pub fn stop_and_wait(&self, timeout: Duration) -> Result<String, EngineError> {
        let _stopped = self.stop()?;
        self.wait(timeout)
    }

    /// Shuts the engine down, on this handle and every clone: refuses new
    /// work, wakes any [`Self::load_model`] or [`Self::unload_model`] callers
    /// waiting on a release reservation with [`EngineError::ShutDown`], pauses
    /// a recording (stopping the microphone and saving the open segment's
    /// audio, which the next launch offers to retry), then terminally frees
    /// the speech model. Idempotent: any later call, on any clone or thread,
    /// returns only once resident context destruction completes.
    ///
    /// On macOS a consumer MUST call this before the process exits.
    /// ggml's Metal device is a C++ static freed at exit, and it
    /// aborts the process (`GGML_ASSERT([rsets->data count] == 0)`) while a
    /// model context is still alive. Dropping every `Engine` handle is NOT
    /// enough, because a job thread may still hold the engine.
    ///
    /// It blocks for at most the one model load, reversible release or
    /// transcription already running, which finishes first; calls still
    /// waiting for the model are refused. Never call it from the events
    /// callback: it deadlocks, like every other session-locking method
    /// ([`Self::model_status`] is the callback-safe exception). Afterwards
    /// actions and lifecycle calls are refused with [`EngineError::ShutDown`]
    /// while [`Self::state`] and [`Self::model_status`] still answer, and a
    /// transcription that finished during shutdown may still record its
    /// outcome on its job thread. It releases the cleanup model kept warm in
    /// Ollama (best effort, on the calling thread; the Ollama adapter waits at
    /// most [`RELEASE_TIMEOUT`], 2 s).
    #[must_use]
    pub fn shutdown(&self) -> ShutdownReport {
        let ports = self.0.ports();
        let mut session = lock(&self.0.session);
        let first = !self.0.shut.swap(true, Ordering::SeqCst);
        let paused_recording = first && session.dictation.apply(Action::Pause, "", &ports).is_ok();
        self.0.condvar.notify_all();
        while session.switching {
            session = self
                .0
                .condvar
                .wait(session)
                .unwrap_or_else(PoisonError::into_inner);
        }
        drop(session);
        let freed_model = self.0.adapters.transcriber.unload();
        if first {
            self.0.keep_warm.shutdown();
        }
        ShutdownReport {
            first,
            paused_recording,
            freed_model,
        }
    }

    /// The recording library, newest first; empty when the library is off.
    /// It does not wait for the session.
    #[must_use]
    pub fn library(&self) -> Vec<LibraryEntry> {
        if self.0.library.is_on() {
            library::list(&self.0.files)
        } else {
            Vec::new()
        }
    }

    /// The transcript of library entry `id`.
    ///
    /// # Errors
    ///
    /// [`EngineError::NotInLibrary`]: the id names no entry, its transcript
    /// is unreadable, or the library is off.
    pub fn library_transcript(&self, id: &str) -> Result<String, EngineError> {
        if !self.0.library.is_on() {
            return Err(EngineError::NotInLibrary);
        }
        library::transcript(&self.0.files, id).ok_or(EngineError::NotInLibrary)
    }

    /// Puts library entry `id`'s transcript on the clipboard.
    ///
    /// # Errors
    ///
    /// [`Self::library_transcript`]'s; [`EngineError::Refused`] with
    /// [`DictationError::Clipboard`] when the clipboard cannot be written.
    pub fn library_copy(&self, id: &str) -> Result<(), EngineError> {
        let text = self.library_transcript(id)?;
        self.0
            .clipboard
            .write(&text)
            .map_err(|e| EngineError::Refused(DictationError::Clipboard(e)))
    }

    /// The default glossary's absolute path: `vocabulary.txt` in the data
    /// folder.
    fn default_vocabulary(&self) -> String {
        self.0
            .files
            .root()
            .join(VOCABULARY)
            .to_string_lossy()
            .into_owned()
    }

    /// The default learned list's absolute path: `learned.txt` in the data
    /// folder.
    fn default_learned_vocabulary(&self) -> String {
        self.0
            .files
            .root()
            .join(LEARNED)
            .to_string_lossy()
            .into_owned()
    }

    /// The default model folder's absolute path: `models` in the data folder.
    fn default_model_folder(&self) -> String {
        self.0
            .files
            .root()
            .join(MODEL_FOLDER)
            .to_string_lossy()
            .into_owned()
    }

    /// The user's settings (the defaults where none are saved), with the
    /// glossary, the learned list and the model folder always absolute paths
    /// and both models always named ([`EngineConfig::summary_model`] where
    /// none is saved).
    #[must_use]
    pub fn settings(&self) -> Settings {
        let mut s = settings::load(&self.0.files);
        if s.vocabulary.is_empty() {
            s.vocabulary = self.default_vocabulary();
        }
        if s.learned_vocabulary.is_empty() {
            s.learned_vocabulary = self.default_learned_vocabulary();
        }
        if s.model_folder.is_empty() {
            s.model_folder = self.default_model_folder();
        }
        for model in [&mut s.summary_model, &mut s.cleanup_model] {
            if model.is_empty() {
                model.clone_from(&self.0.default_model);
            }
        }
        s
    }

    /// Saves the user's settings and answers with them as [`Self::settings`]
    /// reads them back. Every field is replaced, except that an empty
    /// `vocabulary` keeps the saved one, and the default glossary's absolute
    /// path is saved as `""` (the default, wherever the data folder is).
    /// Likewise for `learned_vocabulary`: empty keeps the saved one, and its
    /// default absolute path is saved as `""`. Likewise for `model_folder`:
    /// empty keeps the saved one, and its default absolute path is saved as
    /// `""`; a relative path is stored verbatim and dropped by
    /// [`settings::load`] on read. Each write is logged to
    /// `model-log.jsonl`. Likewise for each of
    /// `summary_model` and `cleanup_model`: empty keeps
    /// the saved one, and [`EngineConfig::summary_model`] is saved as `""`.
    /// `input_device` is saved verbatim: `""` means the Mac's default input
    /// device. `speech_model` keeps exact catalog IDs and `""` (Automatic);
    /// an unrecognized non-empty string normalizes to `""` and logs a safe
    /// dropped record to `model-log.jsonl` on success. When the normalized
    /// speech model preference changes, the session revision advances and an
    /// ordered [`Event::State`] is published under the session lock; an
    /// unchanged normalized preference or a write failure publishes no event
    /// and leaves the revision unchanged.
    ///
    /// # Errors
    ///
    /// [`EngineError::ModelBusy`]: `speech_model` changed while recording,
    /// paused, transcribing, downloading, loading, releasing or while a speech
    /// job (`Warm` / `Segment`) is queued or running;
    /// [`EngineError::Settings`]: the file cannot be written;
    /// [`EngineError::ShutDown`]: the engine has shut down.
    #[expect(
        clippy::too_many_lines,
        reason = "serializes busy checks, settings persistence, unlocked native release/verification, and ordered state publishing"
    )]
    pub fn set_settings(&self, mut s: Settings) -> Result<Settings, EngineError> {
        let mut session = lock(&self.0.session);
        while session.switching {
            self.refuse_if_shut()?;
            session = self
                .0
                .condvar
                .wait(session)
                .unwrap_or_else(PoisonError::into_inner);
        }
        self.refuse_if_shut()?;
        let requested = s.model_folder.clone();
        let saved = settings::load(&self.0.files);
        if s.vocabulary.is_empty() {
            s.vocabulary = saved.vocabulary;
        } else if s.vocabulary == self.default_vocabulary() {
            s.vocabulary = String::new();
        }
        if s.learned_vocabulary.is_empty() {
            s.learned_vocabulary = saved.learned_vocabulary;
        } else if s.learned_vocabulary == self.default_learned_vocabulary() {
            s.learned_vocabulary = String::new();
        }
        if s.model_folder.is_empty() {
            s.model_folder = saved.model_folder.clone();
        } else if s.model_folder == self.default_model_folder() {
            s.model_folder = String::new();
        }
        s.keep_segments = saved.keep_segments;
        for (model, kept) in [
            (&mut s.summary_model, saved.summary_model),
            (&mut s.cleanup_model, saved.cleanup_model),
        ] {
            if model.is_empty() {
                *model = kept;
            } else if *model == self.0.default_model {
                model.clear();
            }
        }
        let speech_input = settings::classify_speech_model(&s.speech_model);
        let requested_model = match speech_input {
            settings::SpeechModelInput::Recognized(model) => Some(model),
            settings::SpeechModelInput::Automatic => None,
            settings::SpeechModelInput::Dropped => {
                s.speech_model.clear();
                None
            }
        };
        let preference_changed = requested_model != session.dictation.requested_model();
        let was_busy = self.0.is_speech_busy(&session);
        if preference_changed && was_busy {
            return Err(EngineError::ModelBusy);
        }

        let new_effective_folder = if Path::new(&s.model_folder).is_absolute() {
            s.model_folder.clone()
        } else {
            String::new()
        };
        let folder_changed = new_effective_folder != saved.model_folder;

        if let Err(e) = settings::save(&self.0.files, &s) {
            return Err(EngineError::Settings(e.to_string()));
        }
        let answered = self.settings();
        let line = SettingsLine {
            event: "settings",
            requested: &requested,
            stored: &s.model_folder,
            answered: &answered.model_folder,
            dropped: !s.model_folder.is_empty() && answered.model_folder != s.model_folder,
        };
        if let Ok(text) = serde_json::to_string(&line) {
            scriber_core::store::log_model(&self.0.files, &text);
        }

        if let Some(catalog) = &self.0.catalog {
            if preference_changed {
                session.switching = true;
                let mut switch_guard = SwitchGuard::new(Arc::clone(&self.0));
                let old_model = catalog.runtime.active_model();
                let old_path = catalog.runtime.target_path();
                drop(session);
                let resolved = catalog.resolve(&self.0.files, requested_model);
                let target_changed = resolved.effective != old_model || resolved.path != old_path;
                if target_changed {
                    let _freed = self.0.adapters.transcriber.release();
                }
                let mut post_switch = lock(&self.0.session);
                if speech_input == settings::SpeechModelInput::Dropped {
                    log_dropped_speech_model(&self.0.files, "settings", resolved.effective);
                }
                let missing_path =
                    (!resolved.verified).then(|| resolved.path.display().to_string());
                if target_changed {
                    catalog.runtime.retarget_catalog(
                        resolved.effective,
                        resolved.path,
                        resolved.verified,
                    );
                }
                *lock(&self.0.published_status) = PublishedModelStatus {
                    requested_model,
                    effective_model: resolved.effective,
                    catalog_install_state: resolved.install_state,
                    missing_path,
                };
                let ports = self.0.ports();
                if self.0.shut.load(Ordering::SeqCst) {
                    let _snap = post_switch
                        .dictation
                        .set_requested_model(requested_model, &ports);
                } else if target_changed {
                    let snapshot = post_switch.dictation.retarget_speech_model(
                        requested_model,
                        resolved.source,
                        &ports,
                    );
                    (self.0.events)(Event::State(snapshot));
                } else if let Some(snapshot) = post_switch
                    .dictation
                    .set_requested_model(requested_model, &ports)
                {
                    (self.0.events)(Event::State(snapshot));
                }
                post_switch.switching = false;
                self.0.condvar.notify_all();
                drop(post_switch);
                switch_guard.disarmed = true;
                drop(switch_guard);
                self.0.keep_warm.refresh(|| self.settings());
                return Ok(answered);
            }
            if folder_changed {
                session.switching = true;
                let mut switch_guard = SwitchGuard::new(Arc::clone(&self.0));
                let current_model = catalog.runtime.active_model();
                drop(session);
                let install_state = catalog.scan_folder(&self.0.files, &new_effective_folder);
                let new_rel = store::model_path_for_in(&new_effective_folder, current_model);
                let new_path = self.0.files.root().join(new_rel);
                let new_verified =
                    install_state.get(&current_model) == Some(&ModelInstallState::Verified);
                catalog
                    .runtime
                    .retarget_catalog(current_model, new_path.clone(), new_verified);
                {
                    let mut published = lock(&self.0.published_status);
                    published.catalog_install_state = install_state;
                    published.missing_path =
                        (!new_verified).then(|| new_path.display().to_string());
                }
                let mut post_folder = lock(&self.0.session);
                if speech_input == settings::SpeechModelInput::Dropped {
                    log_dropped_speech_model(&self.0.files, "settings", current_model);
                }
                let release_now = !self.0.is_speech_busy(&post_folder);
                if !release_now {
                    post_folder.pending_stale_release = true;
                }
                post_folder.switching = false;
                self.0.condvar.notify_all();
                drop(post_folder);
                switch_guard.disarmed = true;
                drop(switch_guard);
                if release_now {
                    self.0.release_stale_catalog_context();
                }
                self.0.keep_warm.refresh(|| self.settings());
                return Ok(answered);
            }
        }

        if speech_input == settings::SpeechModelInput::Dropped {
            log_dropped_speech_model(
                &self.0.files,
                "settings",
                self.0.adapters.transcriber.active_model(),
            );
        }
        if preference_changed {
            lock(&self.0.published_status).requested_model = requested_model;
            let ports = self.0.ports();
            if let Some(snapshot) = session
                .dictation
                .set_requested_model(requested_model, &ports)
            {
                (self.0.events)(Event::State(snapshot));
            }
        }
        drop(session);
        self.0.keep_warm.refresh(|| self.settings());
        Ok(answered)
    }

    /// Replaces or clears the in-memory Ollama Cloud API key used by
    /// `ollama-cloud:<tag>` cleanup jobs. `None` and blank or whitespace-only
    /// strings clear the key; non-blank strings preserve their exact bytes
    /// without writing to disk or logs. Takes only the per-engine credential
    /// lock (independent of the session lock), so it is safe to call from an
    /// [`Event::State`] callback and does not block on in-flight HTTP
    /// requests. In-flight cleanup requests keep the key they captured when
    /// execution began.
    pub fn set_ollama_cloud_key(&self, api_key: Option<String>) {
        *lock(&self.0.ollama_cloud_key) = normalize_api_key(api_key);
    }

    /// The names of the text-generating models installed on the Ollama server
    /// ([`EngineConfig::ollama_url`]), embedding models hidden, sorted ([`installed_models`]). It
    /// takes no session lock and still works after [`Self::shutdown`].
    ///
    /// # Errors
    ///
    /// [`EngineError::Ollama`]: the server cannot be reached or answers
    /// with no model list.
    pub fn ollama_models(&self) -> Result<Vec<String>, EngineError> {
        installed_models(&self.0.ollama_url).map_err(|e| EngineError::Ollama(e.0))
    }

    /// The input devices there are now: the system default's name and every
    /// other one's, for choosing [`Settings::input_device`]. It takes no
    /// session lock and still works after [`Self::shutdown`].
    ///
    /// # Errors
    ///
    /// [`EngineError::Microphones`]: the devices cannot be listed.
    pub fn input_devices(&self) -> Result<InputDevices, EngineError> {
        self.0
            .adapters
            .recorder
            .inputs()
            .map_err(|e| EngineError::Microphones(e.0))
    }

    /// Opens the glossary ([`Self::settings`]' `vocabulary`) in the text
    /// editor, creating it empty first when it is missing. It still works
    /// after [`Self::shutdown`].
    ///
    /// # Errors
    ///
    /// [`EngineError::Editor`]: the file cannot be created, or the editor
    /// cannot be started or fails.
    pub fn open_vocabulary(&self) -> Result<(), EngineError> {
        let path = PathBuf::from(self.settings().vocabulary);
        self.0
            .editor
            .open(&path)
            .map_err(|e| EngineError::Editor(e.to_string()))
    }

    /// Opens the learned list ([`Self::settings`]' `learned_vocabulary`) in
    /// the text editor, creating it empty first when it is missing. It still
    /// works after [`Self::shutdown`].
    ///
    /// # Errors
    ///
    /// [`EngineError::Editor`]: the file cannot be created, or the editor
    /// cannot be started or fails.
    pub fn open_learned_vocabulary(&self) -> Result<(), EngineError> {
        let path = PathBuf::from(self.settings().learned_vocabulary);
        self.0
            .editor
            .open(&path)
            .map_err(|e| EngineError::Editor(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read;
    use std::sync::Arc;

    use tempfile::TempDir;

    use super::{
        Adapters, Captured, Cleaner, Clock, Downloader, Encoder, Engine, EngineConfig,
        InputDevices, LevelSink, LexiconSource, LocalTime, ModelSource, PortError, Recorder,
        SpeechModel, Summarizer, TranscribeHint, Transcriber, Transcription, Warmer, fail,
    };

    struct StubAdapters;

    impl Recorder for StubAdapters {
        fn start(&self, _device: &str, _split_ms: u64) -> Result<String, PortError> {
            Ok(String::new())
        }

        fn inputs(&self) -> Result<InputDevices, PortError> {
            Ok(InputDevices::new(None, []))
        }

        fn stop(&self) -> Result<Captured, PortError> {
            Ok(Captured::new(Vec::new(), 1, 16_000))
        }

        fn take_closed(&self) -> Vec<Captured> {
            Vec::new()
        }

        fn on_split(&self, _notify: Arc<dyn Fn() + Send + Sync>) {}
    }

    impl Transcriber for StubAdapters {
        fn active_model(&self) -> SpeechModel {
            SpeechModel::WhisperLargeV3Turbo
        }

        fn missing_model(&self) -> Option<String> {
            Some("missing".to_string())
        }

        fn is_loaded(&self) -> bool {
            false
        }

        fn warm(&self) -> Result<(), PortError> {
            Ok(())
        }

        fn transcribe(
            &self,
            _samples: &[f32],
            _hint: &TranscribeHint,
        ) -> Result<Transcription, PortError> {
            Ok(Transcription::Timed(Vec::new()))
        }

        fn transcribe_loaded(
            &self,
            _samples: &[f32],
            _hint: &TranscribeHint,
        ) -> Result<Transcription, PortError> {
            Ok(Transcription::Timed(Vec::new()))
        }

        fn release(&self) -> bool {
            false
        }

        fn unload(&self) -> bool {
            false
        }
    }

    impl Downloader for StubAdapters {
        fn open(&self, _url: &str) -> Result<Box<dyn Read>, PortError> {
            Err(fail("unused"))
        }
    }

    impl Clock for StubAdapters {
        fn now(&self) -> LocalTime {
            LocalTime {
                year: 2026,
                month: 10,
                day: 26,
                hour: 14,
                minute: 3,
                second: 9,
            }
        }
    }

    impl Encoder for StubAdapters {
        fn to_m4a(&self, _wav: &str, _m4a: &str) -> Result<(), PortError> {
            Ok(())
        }
    }

    impl Summarizer for StubAdapters {
        fn summarize(&self, _model: &str, _transcript: &str) -> Result<String, PortError> {
            Ok("stub-summary".to_string())
        }
    }

    impl Cleaner for StubAdapters {
        fn clean(
            &self,
            _model: &str,
            _system: &str,
            _request: &str,
        ) -> Result<scriber_core::cleanup::Reply, PortError> {
            Ok(scriber_core::cleanup::Reply::new(String::new()))
        }
    }

    impl Warmer for StubAdapters {
        fn warm(&self, _model: &str) -> Result<(), PortError> {
            Ok(())
        }

        fn release(&self, _model: &str) -> Result<(), PortError> {
            Ok(())
        }
    }

    fn stub_adapters(_level: LevelSink) -> Adapters {
        Adapters {
            recorder: Box::new(StubAdapters),
            transcriber: Box::new(StubAdapters),
            downloader: Box::new(StubAdapters),
            clock: Box::new(StubAdapters),
            encoder: Box::new(StubAdapters),
            summarizer: Box::new(StubAdapters),
            cleaner: Box::new(StubAdapters),
            warmer: Arc::new(StubAdapters),
        }
    }

    /// Exercises the test-only stub methods that `Engine::with_adapters` does
    /// not invoke during `Inner::ports` inspection so `lib.rs` stays at 100%
    /// line coverage under `llvm-cov`.
    fn cover_stub_adapters(stub: &StubAdapters) {
        assert!(stub.start("", 0).is_ok(), "stub recorder start");
        assert!(stub.inputs().is_ok(), "stub recorder inputs");
        assert!(stub.stop().is_ok(), "stub recorder stop");
        assert!(stub.take_closed().is_empty(), "stub recorder take_closed");
        assert_eq!(
            stub.active_model(),
            SpeechModel::WhisperLargeV3Turbo,
            "stub transcriber active_model"
        );
        assert!(!stub.is_loaded(), "stub transcriber is_loaded");
        assert!(Transcriber::warm(stub).is_ok(), "stub transcriber warm");
        assert!(
            stub.transcribe(&[], &TranscribeHint::default()).is_ok(),
            "stub transcribe"
        );
        assert!(
            stub.transcribe_loaded(&[], &TranscribeHint::default())
                .is_ok(),
            "stub transcribe_loaded"
        );
        assert!(!Transcriber::release(stub), "stub transcriber release");
        assert!(stub.open("").is_err(), "stub downloader open");
        assert!(Warmer::warm(stub, "").is_ok(), "stub warmer warm");
        assert!(Warmer::release(stub, "").is_ok(), "stub warmer release");
    }

    #[test]
    fn library_summaries_controls_summarizer_presence_in_ports() {
        cover_stub_adapters(&StubAdapters);
        for library_summaries in [true, false] {
            let dir = TempDir::new().unwrap();
            let config = EngineConfig {
                model: ModelSource::Local {
                    model: SpeechModel::WhisperLargeV3Turbo,
                    path: dir.path().join("missing.gguf"),
                },
                library: true,
                library_summaries,
                lexicon: LexiconSource::None,
                ..EngineConfig::new(dir.path())
            };
            let engine = Engine::with_adapters(config, stub_adapters, Arc::new(|_| {}));
            assert!(
                engine.act(super::Action::New, "").is_ok(),
                "library_summaries={library_summaries}: engine accepts actions"
            );
            let ports = engine.0.ports();
            let lib = ports.library.expect("library ports should be enabled");
            assert_eq!(lib.clock.now().year, 2026, "clock attached");
            assert!(lib.encoder.to_m4a("", "").is_ok(), "encoder attached");
            assert_eq!(
                lib.summarizer.is_some(),
                library_summaries,
                "library_summaries={library_summaries}: summarizer presence"
            );
            if let Some(summarizer) = lib.summarizer {
                assert_eq!(
                    summarizer.summarize("", "").unwrap(),
                    "stub-summary",
                    "attached summarizer forwards to the configured adapter"
                );
            }
            assert_eq!(
                ports
                    .cleaner
                    .expect("cleaner should stay attached")
                    .clean("", "", "")
                    .unwrap()
                    .transcript,
                "",
                "library_summaries={library_summaries}: cleaner stays attached"
            );
            let _report = engine.shutdown();
        }
    }

    struct PresentStub;

    impl Transcriber for PresentStub {
        fn active_model(&self) -> SpeechModel {
            SpeechModel::WhisperLargeV3Turbo
        }
        fn missing_model(&self) -> Option<String> {
            None
        }
        fn is_loaded(&self) -> bool {
            true
        }
        fn warm(&self) -> Result<(), PortError> {
            Ok(())
        }
        fn transcribe(&self, _: &[f32], _: &TranscribeHint) -> Result<Transcription, PortError> {
            Ok(Transcription::Timed(Vec::new()))
        }
        fn transcribe_loaded(
            &self,
            _: &[f32],
            _: &TranscribeHint,
        ) -> Result<Transcription, PortError> {
            Ok(Transcription::Timed(Vec::new()))
        }
        fn release(&self) -> bool {
            false
        }
        fn unload(&self) -> bool {
            false
        }
    }

    #[test]
    fn jobs_send_spawn_failure_and_unwind_clear_speech_count_without_relocking_session() {
        use std::sync::atomic::Ordering;

        let dir = TempDir::new().unwrap();
        let config = EngineConfig {
            model: ModelSource::Local {
                model: SpeechModel::WhisperLargeV3Turbo,
                path: dir.path().join("missing.gguf"),
            },
            model_lifecycle: super::ModelLifecycle::Managed,
            lexicon: LexiconSource::None,
            ..EngineConfig::new(dir.path())
        };
        let engine = Engine::with_adapters(config, stub_adapters, Arc::new(|_| {}));
        assert!(
            engine.act(super::Action::New, "").is_ok(),
            "action emits event"
        );

        assert_eq!(
            PresentStub.active_model(),
            SpeechModel::WhisperLargeV3Turbo,
            "helper active_model"
        );
        assert!(PresentStub.is_loaded(), "helper loaded");
        assert!(PresentStub.warm().is_ok(), "helper warm");
        assert!(
            PresentStub
                .transcribe(&[], &TranscribeHint::default())
                .is_ok(),
            "helper transcribe"
        );
        assert!(
            PresentStub
                .transcribe_loaded(&[], &TranscribeHint::default())
                .is_ok(),
            "helper transcribe_loaded"
        );
        assert!(!PresentStub.release(), "helper release");
        assert!(!PresentStub.unload(), "helper unload");
        let mut scratch = super::Dictation::default();
        let scratch_ports = super::Ports {
            transcriber: &PresentStub,
            ..engine.0.ports()
        };
        scratch.new_session(&scratch_ports).unwrap();
        scratch.record(&scratch_ports).unwrap();
        let speech_job = scratch.pause(&scratch_ports).unwrap().unwrap();
        assert!(speech_job.uses_speech_model(), "segment is a speech job");

        // Hold the session mutex on this thread — exactly as Dictation::apply does —
        // and fail spawn: must not deadlock and must leave speech_jobs == 0.
        let held = super::lock(&engine.0.session);
        let err = engine
            .0
            .queue
            .send_with(speech_job.clone(), |_, _| {
                Err(std::io::Error::other("simulated spawn failure"))
            })
            .unwrap_err();
        assert!(
            err.0.contains("simulated spawn failure"),
            "spawn error surfaces: {err}"
        );
        assert_eq!(
            engine.0.speech_jobs.load(Ordering::SeqCst),
            0,
            "spawn failure leaves no stranded speech_jobs count"
        );
        drop(held);
        assert_eq!(
            engine.unload_model(),
            Ok(false),
            "unload_model is not stranded in ModelBusy after spawn failure"
        );
        assert!(
            !super::lock(&engine.0.session).releasing,
            "releasing reservation cleared after unload_model"
        );

        // Panic inside spawn while holding the session mutex: unwind must clean
        // up speech_jobs without relocking the held session mutex.
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _held = super::lock(&engine.0.session);
            let _res = engine
                .0
                .queue
                .send_with(speech_job, |_, _| panic!("simulated spawn unwind"));
        }));
        assert!(result.is_err(), "spawn panic caught");
        assert_eq!(
            engine.0.speech_jobs.load(Ordering::SeqCst),
            0,
            "spawn unwind leaves no stranded speech_jobs count"
        );
        assert_eq!(
            engine.unload_model(),
            Ok(false),
            "unload_model is not stranded in ModelBusy after spawn unwind"
        );
        let _report = engine.shutdown();
    }

    #[test]
    fn ollama_cloud_defaults_url_and_setter_completes_under_session_lock() {
        let dir = TempDir::new().unwrap();
        let default_engine = Engine::with_adapters(
            EngineConfig {
                model: ModelSource::Local {
                    model: SpeechModel::WhisperLargeV3Turbo,
                    path: dir.path().join("missing.gguf"),
                },
                model_lifecycle: super::ModelLifecycle::Managed,
                lexicon: LexiconSource::None,
                ..EngineConfig::new(dir.path())
            },
            stub_adapters,
            Arc::new(|_| {}),
        );
        assert!(
            default_engine.act(super::Action::New, "").is_ok(),
            "default engine emits event"
        );
        assert_eq!(
            default_engine.0.ollama_cloud_url,
            super::OLLAMA_CLOUD_URL,
            "None ollama_cloud defaults to OLLAMA_CLOUD_URL"
        );
        assert!(
            super::lock(&default_engine.0.ollama_cloud_key).is_none(),
            "None ollama_cloud starts with no key"
        );
        // Hold the session lock on this thread and update the cloud key: must
        // complete without deadlocking.
        let held = super::lock(&default_engine.0.session);
        default_engine.set_ollama_cloud_key(Some(" synthetic-key ".to_string()));
        assert_eq!(
            super::lock(&default_engine.0.ollama_cloud_key).as_deref(),
            Some(" synthetic-key "),
            "key updated while session lock held with exact bytes preserved"
        );
        default_engine.set_ollama_cloud_key(Some("   \t\n".to_string()));
        assert!(
            super::lock(&default_engine.0.ollama_cloud_key).is_none(),
            "blank key clears credential while session lock held"
        );
        drop(held);
        let _default_report = default_engine.shutdown();

        let blank_url_engine = Engine::with_adapters(
            EngineConfig {
                model: ModelSource::Local {
                    model: SpeechModel::WhisperLargeV3Turbo,
                    path: dir.path().join("missing.gguf"),
                },
                model_lifecycle: super::ModelLifecycle::Managed,
                lexicon: LexiconSource::None,
                ollama_cloud: Some(super::OllamaCloudConfig {
                    url: "   ".to_string(),
                    api_key: Some("   ".to_string()),
                }),
                ..EngineConfig::new(dir.path())
            },
            stub_adapters,
            Arc::new(|_| {}),
        );
        assert!(
            blank_url_engine.act(super::Action::New, "").is_ok(),
            "blank url engine emits event"
        );
        assert_eq!(
            blank_url_engine.0.ollama_cloud_url,
            super::OLLAMA_CLOUD_URL,
            "blank cloud url falls back to OLLAMA_CLOUD_URL"
        );
        assert!(
            super::lock(&blank_url_engine.0.ollama_cloud_key).is_none(),
            "blank initial key is normalized to absent"
        );
        let _blank_report = blank_url_engine.shutdown();
    }

    #[test]
    fn switch_guard_clears_reservation_on_drop_and_test_session_reports_backend() {
        let dir = TempDir::new().unwrap();
        let engine = Engine::with_adapters(
            EngineConfig {
                model_lifecycle: super::ModelLifecycle::Managed,
                lexicon: LexiconSource::None,
                ..EngineConfig::new(dir.path())
            },
            stub_adapters,
            Arc::new(|_| {}),
        );
        assert!(engine.act(super::Action::New, "").is_ok(), "event fires");
        {
            super::lock(&engine.0.session).switching = true;
            let _guard = super::SwitchGuard::new(Arc::clone(&engine.0));
        }
        assert!(
            !super::lock(&engine.0.session).switching,
            "dropping an active SwitchGuard clears switching without finish_locked"
        );
        let _rep = engine.shutdown();

        let session = super::TestLoadedSession {
            backend: "metal".to_string(),
            on_drop: Arc::new(|| {}),
        };
        assert_eq!(
            super::speech_runtime::LoadedSession::backend(&session),
            "metal",
            "TestLoadedSession reports its configured backend name"
        );
    }

    fn test_catalog_controller(
        specs: super::SpecsFn,
        model: SpeechModel,
        path: std::path::PathBuf,
    ) -> super::CatalogController {
        let runtime = Arc::new(super::SpeechRuntime::new_catalog(model, path, false, None));
        super::CatalogController {
            runtime,
            mirrors: super::BTreeMap::new(),
            devices: Arc::new(Vec::new),
            device_selection: None,
            specs,
            verified_cache: std::sync::Mutex::new(super::BTreeMap::new()),
        }
    }

    struct CacheFixture {
        dir: TempDir,
        files: super::DataDir,
        whisper_path: std::path::PathBuf,
        expected: Arc<std::sync::Mutex<(u64, String)>>,
        controller: super::CatalogController,
        len: u64,
        sha_lower: String,
    }

    fn cache_test_fixture() -> CacheFixture {
        use sha2::{Digest as _, Sha256};

        let dir = TempDir::new().unwrap();
        let files = super::DataDir::new(dir.path().to_path_buf());
        let body = b"synthetic-catalog-payload";
        let len = u64::try_from(body.len()).unwrap();
        let sha_lower = format!("{:x}", Sha256::digest(body));
        let models_dir = dir.path().join("models");
        std::fs::create_dir_all(&models_dir).unwrap();
        let whisper_path = models_dir.join(SpeechModel::WhisperLargeV3Turbo.spec().filename);
        std::fs::write(&whisper_path, body).unwrap();

        let expected = Arc::new(std::sync::Mutex::new((len, sha_lower.clone())));
        let expected_for_specs = Arc::clone(&expected);
        let specs: super::SpecsFn = Arc::new(move |model| {
            let mut spec = model.spec();
            let (b, s) = super::lock(&expected_for_specs).clone();
            spec.bytes = b;
            spec.sha256 = s;
            spec
        });
        let controller = test_catalog_controller(
            specs,
            SpeechModel::WhisperLargeV3Turbo,
            whisper_path.clone(),
        );
        CacheFixture {
            dir,
            files,
            whisper_path,
            expected,
            controller,
            len,
            sha_lower,
        }
    }

    fn scan_counting(
        fx: &CacheFixture,
        folder: &str,
        target: &std::path::Path,
    ) -> (super::ModelInstallState, usize) {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let calls = AtomicUsize::new(0);
        let map = fx.controller.scan_folder_with(
            &fx.files,
            folder,
            super::observe_regular_file,
            |p, b, s| {
                if p == target {
                    let _c = calls.fetch_add(1, Ordering::SeqCst);
                }
                super::speech_runtime::verify_file(p, b, s)
            },
        );
        (
            map[&SpeechModel::WhisperLargeV3Turbo],
            calls.load(Ordering::SeqCst),
        )
    }

    #[test]
    fn catalog_scan_folder_caches_unchanged_and_invalidates_on_digest_and_expected_size() {
        let fx = cache_test_fixture();

        // Cold scan invokes verifier and populates cache.
        assert_eq!(
            scan_counting(&fx, "", &fx.whisper_path),
            (super::ModelInstallState::Verified, 1),
            "cold scan verifies intact file once"
        );
        assert!(
            super::lock(&fx.controller.verified_cache)
                .contains_key(&SpeechModel::WhisperLargeV3Turbo),
            "stable cold scan populates cache"
        );

        // Unchanged repeat scan (case-insensitive digest) returns Verified without invoking verifier.
        *super::lock(&fx.expected) = (fx.len, fx.sha_lower.to_ascii_uppercase());
        let repeat = fx.controller.scan_folder_with(
            &fx.files,
            "",
            super::observe_regular_file,
            |p, b, s| {
                assert_ne!(
                    p, fx.whisper_path,
                    "unchanged repeat scan must not invoke verifier or open cached GGUF"
                );
                super::speech_runtime::verify_file(p, b, s)
            },
        );
        assert_eq!(
            repeat.get(&SpeechModel::WhisperLargeV3Turbo),
            Some(&super::ModelInstallState::Verified),
            "unchanged repeat scan returns Verified from cache"
        );

        // Changed expected digest fails closed and evicts cache.
        *super::lock(&fx.expected) = (fx.len, "0".repeat(64));
        assert_eq!(
            scan_counting(&fx, "", &fx.whisper_path),
            (super::ModelInstallState::Invalid, 1),
            "changed expected digest fails closed"
        );
        assert!(
            !super::lock(&fx.controller.verified_cache)
                .contains_key(&SpeechModel::WhisperLargeV3Turbo),
            "failed digest evicts cache"
        );

        // Changed expected byte length fails closed.
        *super::lock(&fx.expected) = (fx.len, fx.sha_lower.clone());
        let _w = fx.controller.scan_folder(&fx.files, "");
        *super::lock(&fx.expected) = (fx.len + 1, fx.sha_lower.clone());
        assert_eq!(
            scan_counting(&fx, "", &fx.whisper_path),
            (super::ModelInstallState::Invalid, 1),
            "changed expected len fails closed"
        );
    }

    #[test]
    fn catalog_scan_folder_invalidates_on_mtime_size_and_path_changes() {
        use std::time::{Duration, SystemTime};

        let fx = cache_test_fixture();
        let body = b"synthetic-catalog-payload";
        let _w1 = fx.controller.scan_folder(&fx.files, "");

        // Changed mtime in place misses cache and re-verifies.
        let old_mtime = std::fs::metadata(&fx.whisper_path)
            .unwrap()
            .modified()
            .unwrap();
        let shifted = old_mtime
            .checked_add(Duration::from_secs(5))
            .unwrap_or(SystemTime::UNIX_EPOCH);
        std::fs::OpenOptions::new()
            .write(true)
            .open(&fx.whisper_path)
            .unwrap()
            .set_modified(shifted)
            .unwrap();
        assert_eq!(
            scan_counting(&fx, "", &fx.whisper_path),
            (super::ModelInstallState::Verified, 1),
            "changed mtime bypasses cache and re-verifies"
        );

        // Changed file size on disk misses cache and evicts.
        std::fs::write(&fx.whisper_path, b"short").unwrap();
        assert_eq!(
            scan_counting(&fx, "", &fx.whisper_path),
            (super::ModelInstallState::Invalid, 1),
            "changed size fails closed"
        );
        assert!(
            !super::lock(&fx.controller.verified_cache)
                .contains_key(&SpeechModel::WhisperLargeV3Turbo),
            "changed size evicts cache"
        );

        // Changed path (different folder) misses cache and updates cached path.
        std::fs::write(&fx.whisper_path, body).unwrap();
        let _w2 = fx.controller.scan_folder(&fx.files, "");
        let alt_dir = fx.dir.path().join("alt-models");
        std::fs::create_dir_all(&alt_dir).unwrap();
        let alt_whisper = alt_dir.join(SpeechModel::WhisperLargeV3Turbo.spec().filename);
        std::fs::write(&alt_whisper, body).unwrap();
        assert_eq!(
            scan_counting(&fx, alt_dir.to_str().unwrap(), &alt_whisper),
            (super::ModelInstallState::Verified, 1),
            "changed path misses cache and verifies new path"
        );
        assert_eq!(
            super::lock(&fx.controller.verified_cache)
                .get(&SpeechModel::WhisperLargeV3Turbo)
                .map(|e| e.path.clone()),
            Some(alt_whisper),
            "cache updated to new verified path"
        );
    }

    #[test]
    fn catalog_scan_folder_fails_closed_on_removal_metadata_failure_and_unavailable_mtime() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::SystemTime;

        let fx = cache_test_fixture();

        // Seed cache, then remove file -> Missing and cache evicted.
        let _w1 = fx.controller.scan_folder(&fx.files, "");
        std::fs::remove_file(&fx.whisper_path).unwrap();
        let removed = fx.controller.scan_folder(&fx.files, "");
        assert_eq!(
            removed.get(&SpeechModel::WhisperLargeV3Turbo),
            Some(&super::ModelInstallState::Missing),
            "removed file reports Missing"
        );
        assert!(
            !super::lock(&fx.controller.verified_cache)
                .contains_key(&SpeechModel::WhisperLargeV3Turbo),
            "removal evicts cache"
        );

        // Restore, seed cache, and check non-regular / unavailable mtime / metadata ENOTDIR.
        std::fs::write(&fx.whisper_path, b"synthetic-catalog-payload").unwrap();
        let _w2 = fx.controller.scan_folder(&fx.files, "");
        assert!(
            super::observe_regular_file(&fx.dir.path().join("models")).is_none(),
            "directory yields no regular-file signature"
        );
        assert!(
            super::signature_from_metadata(
                true,
                fx.len,
                Err(std::io::Error::new(
                    std::io::ErrorKind::Unsupported,
                    "no mtime",
                )),
            )
            .is_none(),
            "unavailable mtime yields no signature"
        );
        assert!(
            super::signature_from_metadata(false, fx.len, Ok(SystemTime::UNIX_EPOCH)).is_none(),
            "non-regular metadata yields no signature"
        );
        let enotdir = fx
            .controller
            .scan_folder(&fx.files, fx.whisper_path.to_str().unwrap());
        assert_eq!(
            enotdir.get(&SpeechModel::WhisperLargeV3Turbo),
            Some(&super::ModelInstallState::Invalid),
            "metadata ENOTDIR returns Invalid"
        );
        assert!(
            !super::lock(&fx.controller.verified_cache)
                .contains_key(&SpeechModel::WhisperLargeV3Turbo),
            "metadata failure evicts cache"
        );

        // Unavailable mtime observer bypasses cache and never admits an entry.
        let _w3 = fx.controller.scan_folder(&fx.files, "");
        let calls = AtomicUsize::new(0);
        let no_mtime = fx.controller.scan_folder_with(
            &fx.files,
            "",
            |_| None,
            |p, b, s| {
                if p == fx.whisper_path {
                    let _c = calls.fetch_add(1, Ordering::SeqCst);
                }
                super::speech_runtime::verify_file(p, b, s)
            },
        );
        assert_eq!(
            no_mtime.get(&SpeechModel::WhisperLargeV3Turbo),
            Some(&super::ModelInstallState::Verified),
            "unavailable mtime still verifies via full verifier"
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "unavailable mtime invokes verifier"
        );
        assert!(
            !super::lock(&fx.controller.verified_cache)
                .contains_key(&SpeechModel::WhisperLargeV3Turbo),
            "unavailable mtime admits no cache entry"
        );
    }

    #[test]
    fn catalog_scan_folder_refuses_cache_admission_on_instability_during_verification() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::{Duration, SystemTime};

        let fx = cache_test_fixture();
        let t1 = SystemTime::UNIX_EPOCH + Duration::from_secs(100);
        let t2 = SystemTime::UNIX_EPOCH + Duration::from_secs(200);
        let cases: [(
            &str,
            Option<super::FileSignature>,
            Option<super::FileSignature>,
        ); 4] = [
            (
                "mtime changed during verification",
                Some(super::FileSignature {
                    len: fx.len,
                    modified: t1,
                }),
                Some(super::FileSignature {
                    len: fx.len,
                    modified: t2,
                }),
            ),
            (
                "after observation disappeared",
                Some(super::FileSignature {
                    len: fx.len,
                    modified: t1,
                }),
                None,
            ),
            (
                "before observation unavailable",
                None,
                Some(super::FileSignature {
                    len: fx.len,
                    modified: t1,
                }),
            ),
            (
                "observed len mismatches expected_bytes",
                Some(super::FileSignature {
                    len: fx.len + 1,
                    modified: t1,
                }),
                Some(super::FileSignature {
                    len: fx.len + 1,
                    modified: t1,
                }),
            ),
        ];
        for (label, before_sig, after_sig) in cases {
            let _seed = fx.controller.scan_folder(&fx.files, "");
            assert!(
                super::lock(&fx.controller.verified_cache)
                    .contains_key(&SpeechModel::WhisperLargeV3Turbo),
                "{label}: cache seeded"
            );
            let step = AtomicUsize::new(0);
            let res = fx.controller.verify_model_with(
                SpeechModel::WhisperLargeV3Turbo,
                &fx.whisper_path,
                fx.len,
                &fx.sha_lower,
                &|_| {
                    if step.fetch_add(1, Ordering::SeqCst) == 0 {
                        before_sig.clone()
                    } else {
                        after_sig.clone()
                    }
                },
                &|_, _, _| super::ModelInstallState::Verified,
            );
            assert_eq!(
                res,
                super::ModelInstallState::Verified,
                "{label}: returns verifier state"
            );
            assert!(
                !super::lock(&fx.controller.verified_cache)
                    .contains_key(&SpeechModel::WhisperLargeV3Turbo),
                "{label}: instability evicts and refuses admission"
            );
        }
    }

    fn promotion_test_engine(dir: &TempDir, body: &[u8]) -> (Engine, u64, String) {
        use std::collections::BTreeMap;

        use sha2::{Digest as _, Sha256};

        let len = u64::try_from(body.len()).unwrap();
        let sha = format!("{:x}", Sha256::digest(body));
        let mut digests = BTreeMap::new();
        for model in SpeechModel::ALL {
            let _inserted = digests.insert(model, (len, sha.clone()));
        }
        let env = super::CatalogTestEnv {
            devices: Vec::new(),
            artifact_digests: digests,
            downloader: Box::new(StubAdapters),
            on_load: Arc::new(|_, _| Ok("cpu".to_string())),
            on_drop: Arc::new(|| {}),
        };
        let engine = Engine::open_catalog_for_test(
            EngineConfig {
                model_lifecycle: super::ModelLifecycle::Managed,
                lexicon: LexiconSource::None,
                ..EngineConfig::new(dir.path())
            },
            env,
            Arc::new(|_| {}),
        );
        (engine, len, sha)
    }

    #[test]
    fn record_catalog_promotion_evicts_until_stable_verification_and_catches_same_length_replacement()
     {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::SystemTime;

        let dir = TempDir::new().unwrap();
        let body = b"promoted-gguf-bytes!";
        let bad_same_len = b"CORRUPTED-GGUF-BYTE!";
        assert_eq!(
            body.len(),
            bad_same_len.len(),
            "same-length replacement fixture"
        );
        let (engine, len, sha) = promotion_test_engine(&dir, body);

        let target_rel =
            scriber_core::store::model_path_for_in("", SpeechModel::WhisperLargeV3Turbo);
        let target_abs = dir.path().join(&target_rel);
        let catalog = engine.0.catalog.as_ref().expect("catalog controller");

        // Seed prior cached entry at an older path; active promotion must evict it and leave no trusted entry.
        let _seeded = super::lock(&catalog.verified_cache).insert(
            SpeechModel::WhisperLargeV3Turbo,
            super::VerifiedCacheEntry {
                path: dir.path().join("other/whisper.gguf"),
                sig: super::FileSignature {
                    len,
                    modified: SystemTime::UNIX_EPOCH,
                },
                sha256: sha,
            },
        );
        std::fs::create_dir_all(target_abs.parent().unwrap()).unwrap();
        std::fs::write(&target_abs, body).unwrap();
        let promoted_mtime = std::fs::metadata(&target_abs).unwrap().modified().unwrap();

        engine
            .0
            .record_catalog_promotion(SpeechModel::WhisperLargeV3Turbo, &target_rel);
        assert!(
            !super::lock(&catalog.verified_cache).contains_key(&SpeechModel::WhisperLargeV3Turbo),
            "active promotion leaves promoted path without a trusted cache entry"
        );
        assert!(
            engine.model_status().is_installed(),
            "active promotion marks installed"
        );
        engine.load_model().unwrap();

        // Deterministic same-length replacement preserving mtime must fail closed via cold scan.
        std::fs::write(&target_abs, bad_same_len).unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&target_abs)
            .unwrap()
            .set_modified(promoted_mtime)
            .unwrap();
        let replaced = catalog.scan_folder(&engine.0.files, "");
        assert_eq!(
            replaced.get(&SpeechModel::WhisperLargeV3Turbo),
            Some(&super::ModelInstallState::Invalid),
            "same-length replacement fails closed via cold verification"
        );
        assert!(
            !super::lock(&catalog.verified_cache).contains_key(&SpeechModel::WhisperLargeV3Turbo),
            "rejected replacement leaves no cache entry"
        );

        // Restoring intact bytes and scanning cold verifies and then admits the cache entry.
        std::fs::write(&target_abs, body).unwrap();
        let cold_calls = AtomicUsize::new(0);
        let verified = catalog.scan_folder_with(
            &engine.0.files,
            "",
            super::observe_regular_file,
            |p, b, s| {
                if p == target_abs {
                    let _c = cold_calls.fetch_add(1, Ordering::SeqCst);
                }
                super::speech_runtime::verify_file(p, b, s)
            },
        );
        assert_eq!(
            verified.get(&SpeechModel::WhisperLargeV3Turbo),
            Some(&super::ModelInstallState::Verified),
            "intact promoted file verifies on cold scan"
        );
        assert_eq!(
            cold_calls.load(Ordering::SeqCst),
            1,
            "post-promotion scan invokes verifier once"
        );
        assert!(
            super::lock(&catalog.verified_cache).contains_key(&SpeechModel::WhisperLargeV3Turbo),
            "stable cold scan after promotion admits trusted cache entry"
        );
        let _rep = engine.shutdown();
    }

    #[test]
    fn record_catalog_promotion_handles_failed_download_and_stale_promotion_cache_rules() {
        use std::time::Duration;

        let dir = TempDir::new().unwrap();
        let body = b"promoted-gguf-bytes!";
        let (engine, _len, _sha) = promotion_test_engine(&dir, body);
        let catalog = engine.0.catalog.as_ref().expect("catalog controller");

        // Failed download never populates the verification cache.
        let _failed_dl = engine.download_model().unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while engine.state().download.is_some() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            engine.state().model_error.is_some(),
            "stub downloader failed download"
        );
        assert!(
            super::lock(&catalog.verified_cache).is_empty(),
            "failed download leaves no trusted cache entry"
        );

        // Seed cache at default folder path, then retarget to a new folder and invoke stale promotion.
        let old_rel = scriber_core::store::model_path_for_in("", SpeechModel::WhisperLargeV3Turbo);
        let old_abs = dir.path().join(&old_rel);
        std::fs::create_dir_all(old_abs.parent().unwrap()).unwrap();
        std::fs::write(&old_abs, body).unwrap();
        let _seeded = catalog.scan_folder(&engine.0.files, "");
        assert!(
            super::lock(&catalog.verified_cache).contains_key(&SpeechModel::WhisperLargeV3Turbo),
            "old path cached before retarget"
        );

        let new_folder = dir.path().join("new-folder");
        std::fs::create_dir_all(&new_folder).unwrap();
        let new_rel = scriber_core::store::model_path_for_in(
            new_folder.to_str().unwrap(),
            SpeechModel::WhisperLargeV3Turbo,
        );
        let new_abs = dir.path().join(&new_rel);
        catalog
            .runtime
            .retarget_catalog(SpeechModel::WhisperLargeV3Turbo, new_abs.clone(), false);
        {
            let mut status = super::lock(&engine.0.published_status);
            let _old_state = status.catalog_install_state.insert(
                SpeechModel::WhisperLargeV3Turbo,
                super::ModelInstallState::Missing,
            );
            status.missing_path = Some(new_abs.display().to_string());
        }

        engine
            .0
            .record_catalog_promotion(SpeechModel::WhisperLargeV3Turbo, &old_rel);
        assert!(
            !super::lock(&catalog.verified_cache).contains_key(&SpeechModel::WhisperLargeV3Turbo),
            "stale promotion evicts cached entry matching the stale promoted path"
        );
        assert!(
            !engine.model_status().is_installed(),
            "stale promotion never marks new active target installed"
        );

        // When cache holds a verified entry at the newer active path, stale promotion preserves it.
        std::fs::write(&new_abs, body).unwrap();
        let _new_verified = catalog.scan_folder(&engine.0.files, new_folder.to_str().unwrap());
        engine
            .0
            .record_catalog_promotion(SpeechModel::WhisperLargeV3Turbo, &old_rel);
        assert_eq!(
            super::lock(&catalog.verified_cache)
                .get(&SpeechModel::WhisperLargeV3Turbo)
                .map(|e| e.path.clone()),
            Some(new_abs),
            "stale promotion for old path preserves cached entry for newer active path"
        );
        let _rep = engine.shutdown();
    }
}
