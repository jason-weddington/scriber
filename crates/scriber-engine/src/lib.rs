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

pub mod cleanup_eval;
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
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::{Duration, Instant, SystemTime};

use scriber_core::cleanup;
use scriber_core::dictation::{Dictation, Job, JobKind};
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
pub use scriber_core::updater::UpdateBlocker;
pub use scriber_core::vocabulary::VocabularyOrder;
pub use speech_runtime::{
    ComputeDevice, ComputeDeviceType, DetailedPhrase, DetailedToken, DeviceBackend,
    DeviceSelection, ModelInstallState, SpeechRuntime, VadFrames, VadInfo, VadRuntime,
    compute_devices, vad_spans, verify_artifact,
};
pub use stream::{STREAM_CHANNELS, STREAM_DEFAULT_LABEL, STREAM_SAMPLE_RATE, StreamRecorder};
pub use warm::Warmer;

use crate::files::{TrackedEncoder, TrackedFiles};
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
    /// Optional fallback Ollama model for summaries and cleanup when
    /// `settings.json` names none (empty by default: unset models stay `""`
    /// and skip Ollama requests until a model is chosen).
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
    /// on, [`DEFAULT_OLLAMA_URL`], and an empty [`Self::summary_model`] so no
    /// Ollama model is assumed until one is selected or configured), no Ollama
    /// Cloud config, [`OPEN`] as the text editor, [`KEEP_WARM_INTERVAL`]
    /// between keep-alive renewals, [`LexiconSource::Bundled`] as the
    /// ordinary-word dictionary, and [`VocabularyOrder::LearnedFirst`] as the
    /// glossary ordering.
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
            summary_model: String::new(),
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
    /// An update install handoff is reserved; ordinary work is refused until
    /// it is cancelled.
    #[error("An update install is reserved.")]
    UpdateInstallReserved,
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

/// Opaque, engine-bound proof that an update install handoff was granted for
/// one attempt.
///
/// Stale or foreign permits cannot cancel another attempt, and dropping a
/// permit does not reopen admission: pass it to
/// [`Engine::cancel_update_install`] if installation is cancelled before
/// shutdown.
#[derive(Debug)]
pub struct UpdateInstallPermit {
    engine_id: u64,
    attempt_id: u64,
}

/// Why [`Engine::try_begin_update_install`] did not grant an update install
/// handoff.
///
/// Every variant carries a safe, typed outcome without settings, paths,
/// transcripts, audio, secrets, or raw [`PortError`] text.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UpdateInstallError {
    /// One or more active work classes prevent installing safely now.
    #[error("Cannot install an update while work is active.")]
    Busy(Vec<UpdateBlocker>),
    /// Flushing pending settings or library writes to durable storage failed;
    /// maps to [`UpdateBlocker::FlushFailed`] for presentation.
    #[error("Could not flush pending saves before installing an update.")]
    FlushFailed,
    /// Another install handoff attempt is already flushing or held.
    #[error("An update install is already reserved.")]
    AlreadyReserved,
    /// The engine has shut down (before or during the flush).
    #[error("The engine has shut down.")]
    ShutDown,
}

/// Monotonic per-process engine identity counter for binding
/// [`UpdateInstallPermit`]s to one [`Engine`] instance without a lock.
static NEXT_ENGINE_ID: AtomicU64 = AtomicU64::new(1);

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

/// Per-engine atomic counts of admitted background jobs for update-install
/// readiness accounting, independent of [`SpeechJobGuard`].
#[derive(Default)]
struct InstallWorkCounters {
    warm: AtomicUsize,
    download: AtomicUsize,
    transcription: AtomicUsize,
    encode: AtomicUsize,
    summary: AtomicUsize,
}

impl InstallWorkCounters {
    fn counter(&self, kind: JobKind) -> &AtomicUsize {
        match kind {
            JobKind::Warm => &self.warm,
            JobKind::Download => &self.download,
            JobKind::Segment | JobKind::Cleanup => &self.transcription,
            JobKind::Encode => &self.encode,
            JobKind::Summary => &self.summary,
        }
    }
}

/// Tracks an admitted worker job for update-install readiness from before
/// spawn through `Dictation::complete`, persistence, event delivery,
/// follow-on worker admissions and stale-release transfer, without relocking
/// the session mutex on spawn failure or unwind.
struct InstallWorkGuard {
    inner: Arc<Inner>,
    kind: JobKind,
    active: bool,
}

impl InstallWorkGuard {
    fn new(inner: Arc<Inner>, kind: JobKind) -> Self {
        let _prev = inner
            .install_work
            .counter(kind)
            .fetch_add(1, Ordering::SeqCst);
        Self {
            inner,
            kind,
            active: true,
        }
    }

    fn finish(&mut self) {
        if self.active {
            self.active = false;
            let _prev = self
                .inner
                .install_work
                .counter(self.kind)
                .fetch_sub(1, Ordering::SeqCst);
        }
    }
}

impl Drop for InstallWorkGuard {
    fn drop(&mut self) {
        self.finish();
    }
}

/// Releases one out-of-lock stale catalog context release reservation on
/// return or unwind.
struct StaleReleaseGuard(Arc<Inner>);

impl Drop for StaleReleaseGuard {
    fn drop(&mut self) {
        let mut session = lock(&self.0.session);
        session.active_stale_releases = session.active_stale_releases.saturating_sub(1);
        self.0.condvar.notify_all();
    }
}

/// Releases an in-progress update-install `Flushing` reservation if syncing
/// unwinds unexpectedly; normal paths disarm it under the session lock.
struct FlushGuard {
    inner: Arc<Inner>,
    disarmed: bool,
}

impl FlushGuard {
    fn new(inner: Arc<Inner>) -> Self {
        Self {
            inner,
            disarmed: false,
        }
    }
}

impl Drop for FlushGuard {
    fn drop(&mut self) {
        if !self.disarmed {
            let mut session = lock(&self.inner.session);
            session.install_gate = InstallGate::Open;
            self.inner.condvar.notify_all();
        }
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

/// Clears the unload reservation if the backend release unwinds.
/// Normal returns clear the reservation under the session lock and disarm the guard.
struct ReleaseGuard {
    inner: Arc<Inner>,
    disarmed: bool,
}

impl ReleaseGuard {
    fn new(inner: Arc<Inner>) -> Self {
        Self {
            inner,
            disarmed: false,
        }
    }
}

impl Drop for ReleaseGuard {
    fn drop(&mut self) {
        if !self.disarmed {
            let mut session = lock(&self.inner.session);
            session.releasing = false;
            self.inner.condvar.notify_all();
        }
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum CacheRetention {
    /// Retains independent verified entries per `(SpeechModel, PathBuf)`.
    MultiPath,
    /// Retains at most one verified path per [`SpeechModel`], evicting any
    /// other cached path for that model whenever verification runs.
    SinglePathPerModel,
}

#[derive(Default)]
struct CatalogCacheState {
    entries: BTreeMap<(SpeechModel, PathBuf), VerifiedCacheEntry>,
    eviction_epoch: u64,
}

struct CatalogCache {
    retention: CacheRetention,
    state: Mutex<CatalogCacheState>,
}

impl CatalogCache {
    fn new_multi_path() -> Self {
        Self {
            retention: CacheRetention::MultiPath,
            state: Mutex::new(CatalogCacheState::default()),
        }
    }

    fn new_single_path() -> Self {
        Self {
            retention: CacheRetention::SinglePathPerModel,
            state: Mutex::new(CatalogCacheState::default()),
        }
    }

    fn cache_matches(
        entry: &VerifiedCacheEntry,
        sig: &FileSignature,
        expected_bytes: u64,
        expected_sha256: &str,
    ) -> bool {
        entry.sig == *sig
            && entry.sig.len == expected_bytes
            && entry.sha256.eq_ignore_ascii_case(expected_sha256)
    }

    fn verify_with(
        &self,
        model: SpeechModel,
        path: &Path,
        expected_bytes: u64,
        expected_sha256: &str,
        observe: &impl Fn(&Path) -> Option<FileSignature>,
        verify: &impl Fn(&Path, u64, &str) -> ModelInstallState,
    ) -> ModelInstallState {
        let start_epoch = lock(&self.state).eviction_epoch;
        let before = observe(path);
        if let Some(sig) = before.as_ref() {
            let key = (model, path.to_path_buf());
            if lock(&self.state).entries.get(&key).is_some_and(|entry| {
                Self::cache_matches(entry, sig, expected_bytes, expected_sha256)
            }) {
                return ModelInstallState::Verified;
            }
        }
        let state = verify(path, expected_bytes, expected_sha256);
        let after = (state == ModelInstallState::Verified)
            .then(|| observe(path))
            .flatten();
        let mut cache = lock(&self.state);
        let key = (model, path.to_path_buf());
        if self.retention == CacheRetention::SinglePathPerModel {
            cache.entries.retain(|(m, _), _| *m != model);
        }
        match (before, after) {
            (Some(b), Some(a))
                if b == a && a.len == expected_bytes && cache.eviction_epoch == start_epoch =>
            {
                let _prev = cache.entries.insert(
                    key,
                    VerifiedCacheEntry {
                        sig: a,
                        sha256: expected_sha256.to_ascii_lowercase(),
                    },
                );
            }
            _ => {
                let _removed = cache.entries.remove(&key);
            }
        }
        state
    }

    fn evict_path(&self, model: SpeechModel, path: &Path) {
        let mut cache = lock(&self.state);
        cache.eviction_epoch = cache.eviction_epoch.wrapping_add(1);
        let _removed = cache.entries.remove(&(model, path.to_path_buf()));
    }

    fn evict_model(&self, model: SpeechModel) {
        let mut cache = lock(&self.state);
        cache.eviction_epoch = cache.eviction_epoch.wrapping_add(1);
        cache.entries.retain(|(m, _), _| *m != model);
    }
}

fn specs_with_digests(artifact_digests: BTreeMap<SpeechModel, (u64, String)>) -> SpecsFn {
    Arc::new(move |model| {
        let mut spec = model.spec();
        if let Some((bytes, sha)) = artifact_digests.get(&model) {
            spec.bytes = *bytes;
            spec.sha256.clone_from(sha);
        }
        spec
    })
}

/// Standalone speech-model catalog inspector and downloader with an isolated
/// multi-folder verification cache.
///
/// Inspects every pinned [`SpeechModel`] in any supplied folder without
/// creating missing folders, and downloads a named catalog model into a target
/// folder with exact size and SHA-256 verification and atomic promotion from
/// an exclusive sibling partial. Neither operation touches any [`Engine`]
/// instance or `settings.json` selection.
pub struct Catalog {
    cache: CatalogCache,
    specs: SpecsFn,
}

impl Default for Catalog {
    fn default() -> Self {
        Self::new()
    }
}

impl Catalog {
    /// Creates a standalone catalog using the pinned [`SpeechModel::spec`]
    /// definitions and an isolated multi-folder verification cache.
    #[must_use]
    pub fn new() -> Self {
        Self {
            cache: CatalogCache::new_multi_path(),
            specs: Arc::new(SpeechModel::spec),
        }
    }

    /// Test-boundary constructor overriding `(bytes, sha256)` only for models
    /// present in `artifact_digests`, preserving pinned `filename` and `url`
    /// and falling back to [`SpeechModel::spec`] for omitted models.
    #[doc(hidden)]
    #[must_use]
    pub fn with_test_digests(artifact_digests: BTreeMap<SpeechModel, (u64, String)>) -> Self {
        Self {
            cache: CatalogCache::new_multi_path(),
            specs: specs_with_digests(artifact_digests),
        }
    }

    fn source_for_spec(spec: &SpeechModelSpec, mirror_url: Option<&str>) -> Source {
        match mirror_url {
            Some(url) => spec.source_with_url(url),
            None => spec.source(),
        }
    }

    /// Reports the verification state of every catalog [`SpeechModel`] in
    /// `folder` (`SpeechModel::ALL`), caching verified regular-file metadata
    /// independently per `(SpeechModel, PathBuf)` without creating a missing
    /// folder.
    #[must_use]
    pub fn install_state(&self, folder: &Path) -> BTreeMap<SpeechModel, ModelInstallState> {
        self.install_state_with(folder, observe_regular_file, speech_runtime::verify_file)
    }

    fn install_state_with(
        &self,
        folder: &Path,
        observe: impl Fn(&Path) -> Option<FileSignature>,
        verify: impl Fn(&Path, u64, &str) -> ModelInstallState,
    ) -> BTreeMap<SpeechModel, ModelInstallState> {
        SpeechModel::ALL
            .into_iter()
            .map(|model| {
                let spec = (self.specs)(model);
                let path = folder.join(&spec.filename);
                let state = self.cache.verify_with(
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

    /// Downloads `model` into `folder` over [`HttpDownloader`] using its
    /// pinned catalog URL, byte length and SHA-256, reporting whole-percent
    /// receipt progress via `progress` and returning the verified target path
    /// after atomic promotion.
    ///
    /// Reaching `received_bytes == total_bytes` in `progress` reports body
    /// receipt only; verification and atomic rename complete only when this
    /// method returns `Ok`. On promotion, `(model, target_path)` is evicted
    /// from this catalog's cache so the next scan verifies the promoted file.
    ///
    /// # Errors
    ///
    /// [`PortError`] if sibling partial reservation, HTTP open/read, byte
    /// count, SHA-256 verification or atomic rename fails. Any partial
    /// reserved by this call is removed best-effort while any existing target
    /// or other writer's partial is left untouched.
    pub fn download_model(
        &self,
        model: SpeechModel,
        folder: &Path,
        progress: impl Fn(Download),
    ) -> Result<PathBuf, PortError> {
        self.download_model_with(model, folder, None, &HttpDownloader::default(), progress)
    }

    /// Downloads `model` into `folder` through `downloader`, optionally
    /// replacing only the URL with `mirror_url` while keeping the catalog
    /// model's pinned byte length and SHA-256.
    ///
    /// Reaching `received_bytes == total_bytes` in `progress` reports body
    /// receipt only; verification and atomic rename complete only when this
    /// method returns `Ok`. On promotion, `(model, target_path)` is evicted
    /// from this catalog's cache so the next scan verifies the promoted file.
    ///
    /// # Errors
    ///
    /// [`PortError`] if sibling partial reservation, download open/read, byte
    /// count, SHA-256 verification or atomic rename fails. Any partial
    /// reserved by this call is removed best-effort while any existing target
    /// or other writer's partial is left untouched.
    pub fn download_model_with(
        &self,
        model: SpeechModel,
        folder: &Path,
        mirror_url: Option<&str>,
        downloader: &dyn Downloader,
        progress: impl Fn(Download),
    ) -> Result<PathBuf, PortError> {
        let spec = (self.specs)(model);
        let source = Self::source_for_spec(&spec, mirror_url);
        let files = DataDir::new(folder.to_path_buf());
        let target_name = spec.filename;
        let total_bytes = source.bytes;
        let on_progress = |received_bytes| {
            progress(Download {
                model,
                received_bytes,
                total_bytes,
            });
        };
        scriber_core::download::fetch_to(&target_name, &source, &files, downloader, &on_progress)
            .map_err(PortError)?;
        let target_path = folder.join(&target_name);
        self.cache.evict_path(model, &target_path);
        Ok(target_path)
    }
}

static SHARED_CATALOG: OnceLock<Catalog> = OnceLock::new();

fn shared_catalog() -> &'static Catalog {
    SHARED_CATALOG.get_or_init(Catalog::new)
}

/// Reports the verification state of every pinned catalog [`SpeechModel`] in
/// `folder` (`SpeechModel::ALL`), backed by a process-shared multi-folder
/// verification cache and leaving a missing folder absent.
#[must_use]
pub fn catalog_install_state(folder: &Path) -> BTreeMap<SpeechModel, ModelInstallState> {
    shared_catalog().install_state(folder)
}

/// Downloads the pinned catalog artifact for `model` into `folder` via
/// [`HttpDownloader`], verifying exact catalog size and SHA-256, atomically
/// promoting from an exclusive sibling partial, and evicting
/// `(model, target_path)` from the process-shared catalog cache on promotion
/// without touching any [`Engine`] or selection.
///
/// # Errors
///
/// [`PortError`] if sibling partial reservation, HTTP open/read, byte count,
/// SHA-256 verification or atomic rename fails.
pub fn download_catalog_model(
    model: SpeechModel,
    folder: &Path,
    progress: impl Fn(Download),
) -> Result<PathBuf, PortError> {
    download_catalog_model_with(model, folder, None, &HttpDownloader::default(), progress)
}

/// Downloads the pinned catalog artifact for `model` into `folder` through
/// `downloader`, optionally replacing only the URL with `mirror_url` while
/// keeping the pinned catalog byte length and SHA-256, and evicting
/// `(model, target_path)` from the process-shared catalog cache on promotion
/// without touching any [`Engine`] or selection.
///
/// # Errors
///
/// [`PortError`] if sibling partial reservation, download open/read, byte
/// count, SHA-256 verification or atomic rename fails.
pub fn download_catalog_model_with(
    model: SpeechModel,
    folder: &Path,
    mirror_url: Option<&str>,
    downloader: &dyn Downloader,
    progress: impl Fn(Download),
) -> Result<PathBuf, PortError> {
    shared_catalog().download_model_with(model, folder, mirror_url, downloader, progress)
}

struct CatalogController {
    runtime: Arc<SpeechRuntime>,
    mirrors: BTreeMap<SpeechModel, String>,
    devices: Arc<dyn Fn() -> Vec<ComputeDevice> + Send + Sync>,
    device_selection: Option<DeviceSelection>,
    specs: Arc<dyn Fn(SpeechModel) -> SpeechModelSpec + Send + Sync>,
    verified_cache: CatalogCache,
}

impl CatalogController {
    fn scan_folder(
        &self,
        root: &Path,
        configured_folder: &str,
    ) -> BTreeMap<SpeechModel, ModelInstallState> {
        self.scan_folder_with(
            root,
            configured_folder,
            observe_regular_file,
            speech_runtime::verify_file,
        )
    }

    fn scan_folder_with(
        &self,
        root: &Path,
        configured_folder: &str,
        observe: impl Fn(&Path) -> Option<FileSignature>,
        verify: impl Fn(&Path, u64, &str) -> ModelInstallState,
    ) -> BTreeMap<SpeechModel, ModelInstallState> {
        SpeechModel::ALL
            .into_iter()
            .map(|model| {
                let rel = store::model_path_for_in(configured_folder, model);
                let path = root.join(rel);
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
        self.verified_cache.verify_with(
            model,
            path,
            expected_bytes,
            expected_sha256,
            observe,
            verify,
        )
    }

    fn evict_promoted(&self, model: SpeechModel, path: &Path, active: bool) {
        if active {
            self.verified_cache.evict_model(model);
        } else {
            self.verified_cache.evict_path(model, path);
        }
    }

    fn source_for(&self, model: SpeechModel) -> Source {
        let spec = (self.specs)(model);
        match self.mirrors.get(&model) {
            Some(url) => spec.source_with_url(url.clone()),
            None => spec.source(),
        }
    }

    fn resolve(
        &self,
        files: &dyn Files,
        root: &Path,
        requested: Option<SpeechModel>,
    ) -> CatalogResolution {
        let configured_folder = settings::load(files).model_folder;
        let install_state = self.scan_folder(root, &configured_folder);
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
        let path = root.join(rel);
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
        self.send_with_hook(job, spawn, || {})
    }

    fn send_with_hook(
        &self,
        job: Job,
        spawn: impl FnOnce(
            std::thread::Builder,
            Box<dyn FnOnce() + Send>,
        ) -> std::io::Result<std::thread::JoinHandle<()>>,
        after_backend: impl FnOnce() + Send + 'static,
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
        let mut install_work = InstallWorkGuard::new(Arc::clone(&inner), job.kind());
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
                after_backend();
                let mut session = lock(&inner.session);
                if let Some((dl_model, dl_target)) = outcome.promoted_download() {
                    inner.record_catalog_promotion(dl_model, dl_target);
                }
                let complete_ports = inner.ports_for_enqueue();
                let snapshot = session.dictation.complete(outcome, &complete_ports);
                (inner.events)(Event::State(snapshot));
                let stale_release = inner.take_ready_stale_release(&mut session);
                install_work.finish();
                inner.condvar.notify_all();
                drop(session);
                if let Some(stale_guard) = stale_release {
                    inner.release_stale_catalog_context();
                    drop(stale_guard);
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

/// Update-install handoff reservation state protected by `Inner::session`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum InstallGate {
    /// Ordinary work admission is open.
    #[default]
    Open,
    /// An idle install attempt holds exclusion while flushing dirty saves
    /// outside the session lock.
    Flushing {
        attempt_id: u64,
        invalidated_by_shutdown: bool,
    },
    /// Flush succeeded and `attempt_id` holds an active [`UpdateInstallPermit`].
    Held { attempt_id: u64 },
}

impl InstallGate {
    const fn is_reserved(self) -> bool {
        match self {
            Self::Open => false,
            Self::Flushing { .. } | Self::Held { .. } => true,
        }
    }

    fn invalidate_for_shutdown(&mut self) {
        if let Self::Flushing {
            invalidated_by_shutdown,
            ..
        } = self
        {
            *invalidated_by_shutdown = true;
        }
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
    /// Number of in-flight out-of-lock stale catalog context releases
    /// (`Jobs::send_with`, `Engine::act`, or `Engine::set_settings`).
    active_stale_releases: usize,
    /// Per-engine update-install admission gate state.
    install_gate: InstallGate,
    /// Monotonic attempt counter for unique [`UpdateInstallPermit`]s on this
    /// engine.
    next_install_attempt: u64,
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
    engine_id: u64,
    session: Mutex<Session>,
    /// Notified after every job's report, lifecycle reservation completion,
    /// install-gate transition and shutdown, with `session` held.
    condvar: Condvar,
    adapters: Adapters,
    files: Arc<TrackedFiles>,
    clipboard: Arc<dyn Clipboard + Send + Sync>,
    events: Arc<dyn Fn(Event) + Send + Sync>,
    queue: Jobs,
    /// Set (with `session` held) by [`Engine::shutdown`].
    shut: AtomicBool,
    /// Number of admitted `Warm` / `Segment` jobs whose backend work has not
    /// yet finished. Updated atomically so queue admission under `session` and
    /// spawn-failure/unwind cleanup never relock `session`.
    speech_jobs: AtomicUsize,
    /// Admitted worker counts for update-install readiness, kept separate from
    /// `speech_jobs` and held through `Dictation::complete` and transfer.
    install_work: InstallWorkCounters,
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
    /// This launch's recording-start sound, independent of `session`.
    start_sound: menubar::StartSound,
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
            if let Some(inner) = weak.upgrade() {
                inner.handle_split();
            }
        });
    })
}

impl Cleaner for Inner {
    fn clean(&self, model: &str, system: &str, request: &str) -> Result<cleanup::Reply, PortError> {
        let effective = self.effective_model(model);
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
    fn check_admission(&self, session: &Session) -> Result<(), EngineError> {
        if self.shut.load(Ordering::SeqCst) {
            Err(EngineError::ShutDown)
        } else if session.install_gate.is_reserved() {
            Err(EngineError::UpdateInstallReserved)
        } else {
            Ok(())
        }
    }

    fn handle_split(&self) {
        let ports = self.ports();
        let mut session = lock(&self.session);
        if self.check_admission(&session).is_err() {
            return;
        }
        if let Some(snapshot) = session.dictation.split(&ports) {
            (self.events)(Event::State(snapshot));
        }
    }

    fn active_install_blockers(&self, session: &Session) -> Vec<UpdateBlocker> {
        let mut facts = session.dictation.install_facts();
        let transcription_workers =
            u32::try_from(self.install_work.transcription.load(Ordering::SeqCst))
                .unwrap_or(u32::MAX);
        facts.pending_transcriptions = facts
            .pending_transcriptions
            .saturating_add(transcription_workers);
        facts.speech_model_download |= self.install_work.download.load(Ordering::SeqCst) > 0;
        facts.library_audio_encodes = self.install_work.encode.load(Ordering::SeqCst);
        facts.library_title_summaries = self.install_work.summary.load(Ordering::SeqCst);
        facts.speech_model_loading =
            session.active_loads > 0 || self.install_work.warm.load(Ordering::SeqCst) > 0;
        facts.speech_model_unloading =
            session.releasing || session.pending_stale_release || session.active_stale_releases > 0;
        facts.speech_model_switching = session.switching;
        scriber_core::updater::evaluate_blockers(&facts)
    }

    fn is_speech_busy(&self, session: &Session) -> bool {
        session.dictation.speech_model_busy()
            || session.active_loads > 0
            || session.releasing
            || self.speech_jobs.load(Ordering::SeqCst) > 0
    }

    fn begin_stale_release(self: &Arc<Self>, session: &mut Session) -> StaleReleaseGuard {
        session.active_stale_releases = session.active_stale_releases.saturating_add(1);
        StaleReleaseGuard(Arc::clone(self))
    }

    fn take_ready_stale_release(
        self: &Arc<Self>,
        session: &mut Session,
    ) -> Option<StaleReleaseGuard> {
        if session.pending_stale_release && !self.is_speech_busy(session) {
            session.pending_stale_release = false;
            Some(self.begin_stale_release(session))
        } else {
            None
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

    fn effective_model<'a>(&'a self, saved: &'a str) -> &'a str {
        if saved.is_empty() {
            self.default_model.as_str()
        } else {
            saved
        }
    }

    fn ports(&self) -> Ports<'_> {
        let a = &self.adapters;
        let files: &dyn Files = &*self.files;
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

    fn ports_for_enqueue(&self) -> Ports<'_> {
        let saved = settings::load(&*self.files);
        let mut ports = self.ports();
        if self.effective_model(&saved.cleanup_model).trim().is_empty() {
            ports.cleaner = None;
        }
        if let Some(lib) = ports.library.as_mut()
            && self.effective_model(&saved.summary_model).trim().is_empty()
        {
            lib.summarizer = None;
        }
        ports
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
                let specs = specs_with_digests(env.artifact_digests);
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
                    verified_cache: CatalogCache::new_single_path(),
                };
                let resolved = controller.resolve(files, files.root(), requested_model);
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
        let tracked_files = TrackedFiles::new_data_dir(config.data_dir.clone());
        Self::with_adapters_internal(
            config,
            tracked_files,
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
    ///         summarizer: Box::new(Ollama::new("http://127.0.0.1:11434", "")),
    ///         cleaner: Box::new(Ollama::new("http://127.0.0.1:11434", "")),
    ///         warmer: Arc::new(Ollama::new("http://127.0.0.1:11434", "")),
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
        let files = TrackedFiles::new_data_dir(config.data_dir.clone());
        Self::with_adapters_internal(config, files, None, None, None, make, events)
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
        let files = TrackedFiles::new_data_dir(config.data_dir.clone());
        Self::with_adapters_internal(config, files, Some(source), None, None, make, events)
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
        files: TrackedFiles,
        explicit_source: Option<Source>,
        catalog: Option<CatalogController>,
        runtime_status: Option<PublishedModelStatus>,
        make: impl FnOnce(LevelSink) -> Adapters,
        events: Arc<dyn Fn(Event) + Send + Sync>,
    ) -> Self {
        let mut adapters = make(level_sink(Arc::clone(&events)));
        let EngineConfig {
            data_dir: _,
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
        let is_runtime_managed = runtime_status.is_some();
        let files = Arc::new(files);
        adapters.encoder = Box::new(TrackedEncoder::new(adapters.encoder, Arc::clone(&files)));
        let (saved, speech_input) = settings::load_with_speech_model(&*files);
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
        let engine_id = NEXT_ENGINE_ID.fetch_add(1, Ordering::Relaxed);
        let inner = Arc::new_cyclic(|weak| Inner {
            engine_id,
            session: Mutex::default(),
            condvar: Condvar::new(),
            adapters,
            files,
            clipboard,
            events,
            queue: Jobs(Weak::clone(weak)),
            shut: AtomicBool::new(false),
            speech_jobs: AtomicUsize::new(0),
            install_work: InstallWorkCounters::default(),
            can_download: matches!(model, ModelSource::Catalog),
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
            start_sound: menubar::StartSound::default(),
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
            log_dropped_speech_model(&*inner.files, "startup", active);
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

    /// Side-effect-free snapshot of active work classes that currently block an
    /// update install, in canonical core order.
    ///
    /// Never reserves admission, flushes pending saves, cancels work, or
    /// replays a previous [`UpdateInstallError::FlushFailed`].
    #[must_use]
    pub fn update_install_blockers(&self) -> Vec<UpdateBlocker> {
        let session = lock(&self.0.session);
        self.0.active_install_blockers(&session)
    }

    /// Atomically gates new work admission, verifies that no active work blocks
    /// quitting safely, and flushes all surviving tracked settings and library
    /// saves outside the session lock before granting an engine-bound
    /// [`UpdateInstallPermit`].
    ///
    /// If any work is active, returns [`UpdateInstallError::Busy`] immediately
    /// without reserving admission, syncing, or cancelling work. Duplicate
    /// attempts while flushing or held return
    /// [`UpdateInstallError::AlreadyReserved`] without syncing. On sync
    /// failure, releases the live reservation (preserving exact residual dirty
    /// obligations for retry) and returns [`UpdateInstallError::FlushFailed`],
    /// which maps to [`UpdateBlocker::FlushFailed`] for presentation. If
    /// [`Self::shutdown`] ran before or during the flush, returns
    /// [`UpdateInstallError::ShutDown`].
    ///
    /// # Errors
    ///
    /// [`UpdateInstallError::Busy`], [`UpdateInstallError::FlushFailed`],
    /// [`UpdateInstallError::AlreadyReserved`], or
    /// [`UpdateInstallError::ShutDown`].
    pub fn try_begin_update_install(&self) -> Result<UpdateInstallPermit, UpdateInstallError> {
        let attempt_id = {
            let mut session = lock(&self.0.session);
            if self.0.shut.load(Ordering::SeqCst) {
                return Err(UpdateInstallError::ShutDown);
            }
            if session.install_gate.is_reserved() {
                return Err(UpdateInstallError::AlreadyReserved);
            }
            let blockers = self.0.active_install_blockers(&session);
            if !blockers.is_empty() {
                return Err(UpdateInstallError::Busy(blockers));
            }
            session.next_install_attempt = session.next_install_attempt.saturating_add(1);
            let attempt_id = session.next_install_attempt;
            session.install_gate = InstallGate::Flushing {
                attempt_id,
                invalidated_by_shutdown: false,
            };
            self.0.condvar.notify_all();
            attempt_id
        };
        let mut flush_guard = FlushGuard::new(Arc::clone(&self.0));
        let flushed = self.0.files.flush_dirty();
        let mut session = lock(&self.0.session);
        let live_flushing = session.install_gate
            == InstallGate::Flushing {
                attempt_id,
                invalidated_by_shutdown: false,
            };
        flush_guard.disarmed = true;
        if !live_flushing {
            session.install_gate = InstallGate::Open;
            self.0.condvar.notify_all();
            return Err(UpdateInstallError::ShutDown);
        }
        match flushed {
            Ok(()) => {
                session.install_gate = InstallGate::Held { attempt_id };
                Ok(UpdateInstallPermit {
                    engine_id: self.0.engine_id,
                    attempt_id,
                })
            }
            Err(_err) => {
                session.install_gate = InstallGate::Open;
                self.0.condvar.notify_all();
                Err(UpdateInstallError::FlushFailed)
            }
        }
    }

    /// Cancels a granted update install handoff, reopening ordinary work
    /// admission.
    ///
    /// Returns `true` once only when `permit` matches this engine's currently
    /// held attempt; stale, duplicate, or foreign permits and calls while no
    /// permit is held (including while another attempt is flushing) return
    /// `false` without altering exclusion or the live attempt's outcome.
    #[must_use]
    pub fn cancel_update_install(&self, permit: &UpdateInstallPermit) -> bool {
        if permit.engine_id != self.0.engine_id {
            return false;
        }
        let mut session = lock(&self.0.session);
        if session.install_gate
            == (InstallGate::Held {
                attempt_id: permit.attempt_id,
            })
        {
            session.install_gate = InstallGate::Open;
            self.0.condvar.notify_all();
            true
        } else {
            false
        }
    }

    /// Waits while an [`Self::unload_model`] or [`Self::set_settings`] switch
    /// reservation is in progress unless shutdown or an update-install
    /// reservation intervenes, rechecking admission on every wake.
    fn wait_through_release<'a>(
        &self,
        mut session: MutexGuard<'a, Session>,
    ) -> Result<MutexGuard<'a, Session>, EngineError> {
        while session.releasing || session.switching {
            self.0.check_admission(&session)?;
            session = self
                .0
                .condvar
                .wait(session)
                .unwrap_or_else(PoisonError::into_inner);
        }
        self.0.check_admission(&session)?;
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
        let mut release_guard = ReleaseGuard::new(Arc::clone(&self.0));
        drop(session);
        let freed = self.0.adapters.transcriber.release();
        {
            let mut after_release = lock(&self.0.session);
            after_release.releasing = false;
            self.0.condvar.notify_all();
        }
        release_guard.disarmed = true;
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
    /// lifecycle reservations first and refreshing Local AI enqueue
    /// eligibility from the saved settings.
    fn apply_locked(
        &self,
        session: &mut Session,
        action: Action,
        text: &str,
    ) -> Result<Snapshot, EngineError> {
        let ports = self.0.ports_for_enqueue();
        Self::gate_action(session, action, &ports)?;
        session
            .dictation
            .apply(action, text, &ports)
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
        let mut session = lock(&self.0.session);
        self.0.check_admission(&session)?;
        let snapshot = self.apply_locked(&mut session, action, text)?;
        (self.0.events)(Event::State(snapshot.clone()));
        let stale_release = self.0.take_ready_stale_release(&mut session);
        drop(session);
        if let Some(stale_guard) = stale_release {
            self.0.release_stale_catalog_context();
            drop(stale_guard);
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
        self.0.check_admission(session)?;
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
        self.toggle_with_done(|| {})
    }

    /// Like [`Self::toggle`], with a synchronous hook for a successful
    /// shortcut Done. It runs before [`Event::State`] under the session lock
    /// and must not reenter the engine.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Self::toggle`].
    pub fn toggle_with_done(&self, accepted_done: impl FnOnce()) -> Result<Snapshot, EngineError> {
        let ports = self.0.ports();
        let mut session = lock(&self.0.session);
        let shut = self.refuse_if_shut();
        if shut.is_ok() && session.install_gate.is_reserved() {
            return Err(EngineError::UpdateInstallReserved);
        }
        let phase = session.dictation.snapshot(&ports).phase;
        let toggle = menubar::toggle(phase);
        // A press after shutdown still logs its failure: the check comes
        // before the phase is read, in every phase, `nothing` included.
        let result = match shut {
            Err(e) => Err(e),
            Ok(()) => match toggle {
                menubar::Toggle::Record => self.record_locked(&mut session, &ports),
                menubar::Toggle::Act(action) => self.apply_locked(&mut session, action, ""),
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
            if toggle == menubar::Toggle::Act(Action::Done) {
                accepted_done();
            }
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
        if shut.is_ok() && session.install_gate.is_reserved() {
            return Err(EngineError::UpdateInstallReserved);
        }
        let phase = session.dictation.snapshot(&ports).phase;
        let pause = menubar::pause(phase);
        // A press after shutdown still logs its failure: the check comes
        // before the phase is read, in every phase, `nothing` included.
        let result = match shut {
            Err(e) => Err(e),
            Ok(()) => match pause {
                menubar::Toggle::Act(action) => self.apply_locked(&mut session, action, ""),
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

    /// The path of this launch's recording-start sound, `start-sound.aiff` in
    /// the data folder: the start of the AIFF at `source`, cut and written at
    /// the first call and reused afterwards. It plays nothing and takes no
    /// session lock.
    ///
    /// # Errors
    ///
    /// Why the first call could not read, cut or write it.
    pub fn start_sound_path(&self, source: &str) -> Result<String, String> {
        let files = &self.0.files;
        self.0.start_sound.prepare(&**files, source)?;
        Ok(files
            .root()
            .join(scriber_core::store::START_SOUND_FILE)
            .to_string_lossy()
            .into_owned())
    }

    /// Writes one `menubar-log.jsonl` line, best effort, in the shape of the
    /// `model-log.jsonl` write. Takes no lock.
    pub fn log_menubar(&self, event: &menubar::Log<'_>) {
        if let Ok(text) = serde_json::to_string(event) {
            scriber_core::store::log_menubar(&*self.0.files, &text);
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
        session.install_gate.invalidate_for_shutdown();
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
            library::list(&*self.0.files)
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
        library::transcript(&*self.0.files, id).ok_or(EngineError::NotInLibrary)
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
    /// and each unset model answered as [`EngineConfig::summary_model`] (`""`
    /// by default).
    #[must_use]
    pub fn settings(&self) -> Settings {
        let mut s = settings::load(&*self.0.files);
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
    /// the saved one (so an unset choice stays `""`), and an explicit
    /// non-empty [`EngineConfig::summary_model`] fallback is saved as `""`.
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
    pub fn set_settings(&self, mut s: Settings) -> Result<Settings, EngineError> {
        let requested = s.model_folder.clone();
        self.write_settings(&requested, move |saved| {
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
                s.model_folder.clone_from(&saved.model_folder);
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
            s
        })
    }

    /// Puts every setting the Settings window shows back to its default in one
    /// save ([`settings::reset_defaults`]) and answers like
    /// [`Self::set_settings`], whose busy rule, speech-model switch, folder
    /// rescan, `model-log.jsonl` line and [`Event::State`] it shares. It deletes
    /// no file.
    ///
    /// # Errors
    ///
    /// As [`Self::set_settings`]; a refused or failed reset changes nothing.
    pub fn reset_settings(&self) -> Result<Settings, EngineError> {
        self.write_settings("", |saved| settings::reset_defaults(&saved))
    }

    /// The one settings write: `build` turns the saved settings into the ones
    /// to store, under the session lock; `requested` is the model folder as the
    /// caller sent it, for the log.
    #[expect(
        clippy::too_many_lines,
        reason = "serializes busy checks, settings persistence, unlocked native release/verification, and ordered state publishing"
    )]
    fn write_settings(
        &self,
        requested: &str,
        build: impl FnOnce(Settings) -> Settings,
    ) -> Result<Settings, EngineError> {
        let mut session = lock(&self.0.session);
        while session.switching {
            self.0.check_admission(&session)?;
            session = self
                .0
                .condvar
                .wait(session)
                .unwrap_or_else(PoisonError::into_inner);
        }
        self.0.check_admission(&session)?;
        let saved = settings::load(&*self.0.files);
        let saved_folder = saved.model_folder.clone();
        let mut s = build(saved);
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
        let folder_changed = new_effective_folder != saved_folder;

        if let Err(e) = settings::save(&*self.0.files, &s) {
            return Err(EngineError::Settings(e.to_string()));
        }
        let answered = self.settings();
        let line = SettingsLine {
            event: "settings",
            requested,
            stored: &s.model_folder,
            answered: &answered.model_folder,
            dropped: !s.model_folder.is_empty() && answered.model_folder != s.model_folder,
        };
        if let Ok(text) = serde_json::to_string(&line) {
            scriber_core::store::log_model(&*self.0.files, &text);
        }

        if let Some(catalog) = &self.0.catalog {
            if preference_changed {
                session.switching = true;
                let mut switch_guard = SwitchGuard::new(Arc::clone(&self.0));
                let old_model = catalog.runtime.active_model();
                let old_path = catalog.runtime.target_path();
                drop(session);
                let resolved =
                    catalog.resolve(&*self.0.files, self.0.files.root(), requested_model);
                let target_changed = resolved.effective != old_model || resolved.path != old_path;
                if target_changed {
                    let _freed = self.0.adapters.transcriber.release();
                }
                let mut post_switch = lock(&self.0.session);
                if speech_input == settings::SpeechModelInput::Dropped {
                    log_dropped_speech_model(&*self.0.files, "settings", resolved.effective);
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
                let install_state = catalog.scan_folder(self.0.files.root(), &new_effective_folder);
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
                    log_dropped_speech_model(&*self.0.files, "settings", current_model);
                }
                let stale_release = if self.0.is_speech_busy(&post_folder) {
                    post_folder.pending_stale_release = true;
                    None
                } else {
                    Some(self.0.begin_stale_release(&mut post_folder))
                };
                post_folder.switching = false;
                self.0.condvar.notify_all();
                drop(post_folder);
                switch_guard.disarmed = true;
                drop(switch_guard);
                if let Some(stale_guard) = stale_release {
                    self.0.release_stale_catalog_context();
                    drop(stale_guard);
                }
                self.0.keep_warm.refresh(|| self.settings());
                return Ok(answered);
            }
        }

        if speech_input == settings::SpeechModelInput::Dropped {
            log_dropped_speech_model(
                &*self.0.files,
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
    fn armed_release_guard_clears_reservation_on_drop() {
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
        assert!(engine.act(super::Action::New, "").is_ok());
        super::lock(&engine.0.session).releasing = true;
        drop(super::ReleaseGuard::new(Arc::clone(&engine.0)));
        assert!(!super::lock(&engine.0.session).releasing);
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
            verified_cache: super::CatalogCache::new_single_path(),
        }
    }

    fn cached_paths(cache: &super::CatalogCache, model: SpeechModel) -> Vec<std::path::PathBuf> {
        super::lock(&cache.state)
            .entries
            .keys()
            .filter(|(m, _)| *m == model)
            .map(|(_, path)| path.clone())
            .collect()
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
            fx.files.root(),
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
        assert_eq!(
            cached_paths(
                &fx.controller.verified_cache,
                SpeechModel::WhisperLargeV3Turbo
            ),
            vec![fx.whisper_path.clone()],
            "stable cold scan populates cache"
        );

        // Unchanged repeat scan (case-insensitive digest) returns Verified without invoking verifier.
        *super::lock(&fx.expected) = (fx.len, fx.sha_lower.to_ascii_uppercase());
        let repeat = fx.controller.scan_folder_with(
            fx.files.root(),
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
            cached_paths(
                &fx.controller.verified_cache,
                SpeechModel::WhisperLargeV3Turbo
            )
            .is_empty(),
            "failed digest evicts cache"
        );

        // Changed expected byte length fails closed.
        *super::lock(&fx.expected) = (fx.len, fx.sha_lower.clone());
        let _w = fx.controller.scan_folder(fx.files.root(), "");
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
        let m = SpeechModel::WhisperLargeV3Turbo;
        let _w1 = fx.controller.scan_folder(fx.files.root(), "");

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
            cached_paths(&fx.controller.verified_cache, m).is_empty(),
            "changed size evicts cache"
        );

        // Changed path (different folder) retains only the new path; returning to A re-verifies A.
        std::fs::write(&fx.whisper_path, body).unwrap();
        let _w2 = fx.controller.scan_folder(fx.files.root(), "");
        let alt_dir = fx.dir.path().join("alt-models");
        std::fs::create_dir_all(&alt_dir).unwrap();
        let alt_str = alt_dir.to_str().unwrap();
        let alt_whisper = alt_dir.join(m.spec().filename);
        std::fs::write(&alt_whisper, body).unwrap();
        assert_eq!(
            scan_counting(&fx, alt_str, &alt_whisper),
            (super::ModelInstallState::Verified, 1),
            "changed path misses cache and verifies new path"
        );
        assert_eq!(
            cached_paths(&fx.controller.verified_cache, m),
            vec![alt_whisper.clone()],
            "cache updated to retain only the new verified path"
        );
        assert_eq!(
            scan_counting(&fx, "", &fx.whisper_path),
            (super::ModelInstallState::Verified, 1),
            "controller re-verifies A after scanning verified B"
        );

        // Switching to a folder B whose verification fails (Invalid or Missing) still evicts A.
        std::fs::write(&alt_whisper, b"corrupt").unwrap();
        assert_eq!(
            scan_counting(&fx, alt_str, &alt_whisper),
            (super::ModelInstallState::Invalid, 1),
            "scanning corrupt B reports Invalid"
        );
        assert!(
            cached_paths(&fx.controller.verified_cache, m).is_empty(),
            "failed verification on B evicts A from controller cache"
        );
        assert_eq!(
            scan_counting(&fx, "", &fx.whisper_path),
            (super::ModelInstallState::Verified, 1),
            "controller re-verifies A after failed Invalid scan on B"
        );

        std::fs::remove_file(&alt_whisper).unwrap();
        assert_eq!(
            scan_counting(&fx, alt_str, &alt_whisper),
            (super::ModelInstallState::Missing, 1),
            "scanning missing B reports Missing"
        );
        assert!(
            cached_paths(&fx.controller.verified_cache, m).is_empty(),
            "missing B evicts A from controller cache"
        );
        assert_eq!(
            scan_counting(&fx, "", &fx.whisper_path),
            (super::ModelInstallState::Verified, 1),
            "controller re-verifies A after Missing scan on B"
        );
    }

    #[test]
    fn catalog_scan_folder_fails_closed_on_removal_metadata_failure_and_unavailable_mtime() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::SystemTime;

        let fx = cache_test_fixture();

        // Seed cache, then remove file -> Missing and cache evicted.
        let _w1 = fx.controller.scan_folder(fx.files.root(), "");
        std::fs::remove_file(&fx.whisper_path).unwrap();
        let removed = fx.controller.scan_folder(fx.files.root(), "");
        assert_eq!(
            removed.get(&SpeechModel::WhisperLargeV3Turbo),
            Some(&super::ModelInstallState::Missing),
            "removed file reports Missing"
        );
        assert!(
            cached_paths(
                &fx.controller.verified_cache,
                SpeechModel::WhisperLargeV3Turbo
            )
            .is_empty(),
            "removal evicts cache"
        );

        // Restore, seed cache, and check non-regular / unavailable mtime / metadata ENOTDIR.
        std::fs::write(&fx.whisper_path, b"synthetic-catalog-payload").unwrap();
        let _w2 = fx.controller.scan_folder(fx.files.root(), "");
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
            .scan_folder(fx.files.root(), fx.whisper_path.to_str().unwrap());
        assert_eq!(
            enotdir.get(&SpeechModel::WhisperLargeV3Turbo),
            Some(&super::ModelInstallState::Invalid),
            "metadata ENOTDIR returns Invalid"
        );
        assert!(
            cached_paths(
                &fx.controller.verified_cache,
                SpeechModel::WhisperLargeV3Turbo
            )
            .is_empty(),
            "metadata failure evicts cache"
        );

        // Unavailable mtime observer bypasses cache and never admits an entry.
        let _w3 = fx.controller.scan_folder(fx.files.root(), "");
        let calls = AtomicUsize::new(0);
        let no_mtime = fx.controller.scan_folder_with(
            fx.files.root(),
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
            cached_paths(
                &fx.controller.verified_cache,
                SpeechModel::WhisperLargeV3Turbo
            )
            .is_empty(),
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
            let _seed = fx.controller.scan_folder(fx.files.root(), "");
            assert_eq!(
                cached_paths(
                    &fx.controller.verified_cache,
                    SpeechModel::WhisperLargeV3Turbo
                ),
                vec![fx.whisper_path.clone()],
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
                cached_paths(
                    &fx.controller.verified_cache,
                    SpeechModel::WhisperLargeV3Turbo
                )
                .is_empty(),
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
        let _seeded = super::lock(&catalog.verified_cache.state).entries.insert(
            (
                SpeechModel::WhisperLargeV3Turbo,
                dir.path().join("other/whisper.gguf"),
            ),
            super::VerifiedCacheEntry {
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
            cached_paths(&catalog.verified_cache, SpeechModel::WhisperLargeV3Turbo).is_empty(),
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
        let replaced = catalog.scan_folder(engine.0.files.root(), "");
        assert_eq!(
            replaced.get(&SpeechModel::WhisperLargeV3Turbo),
            Some(&super::ModelInstallState::Invalid),
            "same-length replacement fails closed via cold verification"
        );
        assert!(
            cached_paths(&catalog.verified_cache, SpeechModel::WhisperLargeV3Turbo).is_empty(),
            "rejected replacement leaves no cache entry"
        );

        // Restoring intact bytes and scanning cold verifies and then admits the cache entry.
        std::fs::write(&target_abs, body).unwrap();
        let cold_calls = AtomicUsize::new(0);
        let verified = catalog.scan_folder_with(
            engine.0.files.root(),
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
        assert_eq!(
            cached_paths(&catalog.verified_cache, SpeechModel::WhisperLargeV3Turbo),
            vec![target_abs],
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
            super::lock(&catalog.verified_cache.state)
                .entries
                .is_empty(),
            "failed download leaves no trusted cache entry"
        );

        // Seed cache at default folder path, then retarget to a new folder and invoke stale promotion.
        let old_rel = scriber_core::store::model_path_for_in("", SpeechModel::WhisperLargeV3Turbo);
        let old_abs = dir.path().join(&old_rel);
        std::fs::create_dir_all(old_abs.parent().unwrap()).unwrap();
        std::fs::write(&old_abs, body).unwrap();
        let _seeded = catalog.scan_folder(engine.0.files.root(), "");
        assert_eq!(
            cached_paths(&catalog.verified_cache, SpeechModel::WhisperLargeV3Turbo),
            vec![old_abs],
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
            cached_paths(&catalog.verified_cache, SpeechModel::WhisperLargeV3Turbo).is_empty(),
            "stale promotion evicts cached entry matching the stale promoted path"
        );
        assert!(
            !engine.model_status().is_installed(),
            "stale promotion never marks new active target installed"
        );

        // When cache holds a verified entry at the newer active path, stale promotion preserves it.
        std::fs::write(&new_abs, body).unwrap();
        let _new_verified =
            catalog.scan_folder(engine.0.files.root(), new_folder.to_str().unwrap());
        engine
            .0
            .record_catalog_promotion(SpeechModel::WhisperLargeV3Turbo, &old_rel);
        assert_eq!(
            cached_paths(&catalog.verified_cache, SpeechModel::WhisperLargeV3Turbo),
            vec![new_abs],
            "stale promotion for old path preserves cached entry for newer active path"
        );
        let _rep = engine.shutdown();
    }

    struct ScriptedDownloader {
        reply: Result<Vec<u8>, String>,
    }

    impl Downloader for ScriptedDownloader {
        fn open(&self, _url: &str) -> Result<Box<dyn Read>, PortError> {
            match &self.reply {
                Ok(bytes) => Ok(Box::new(std::io::Cursor::new(bytes.clone()))),
                Err(msg) => Err(PortError(msg.clone())),
            }
        }
    }

    fn sorted_dir_names(dir: &std::path::Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn scan_multi_key(
        cache: &super::CatalogCache,
        path: &std::path::Path,
        exp_len: u64,
        exp_sha: &str,
    ) -> (super::ModelInstallState, usize) {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let calls = AtomicUsize::new(0);
        let state = cache.verify_with(
            SpeechModel::WhisperLargeV3Turbo,
            path,
            exp_len,
            exp_sha,
            &super::observe_regular_file,
            &|p, b, s| {
                let _c = calls.fetch_add(1, Ordering::SeqCst);
                super::speech_runtime::verify_file(p, b, s)
            },
        );
        (state, calls.load(Ordering::SeqCst))
    }

    fn two_folder_cache_fixture() -> (
        TempDir,
        std::path::PathBuf,
        std::path::PathBuf,
        u64,
        String,
        super::CatalogCache,
    ) {
        use sha2::{Digest as _, Sha256};

        let dir = TempDir::new().unwrap();
        let folder_a = dir.path().join("folder-a");
        let folder_b = dir.path().join("folder-b");
        std::fs::create_dir_all(&folder_a).unwrap();
        std::fs::create_dir_all(&folder_b).unwrap();
        let body = b"standalone-multi-folder-payload";
        let len = u64::try_from(body.len()).unwrap();
        let sha_lower = format!("{:x}", Sha256::digest(body));
        let name = SpeechModel::WhisperLargeV3Turbo.spec().filename;
        let path_a = folder_a.join(&name);
        let path_b = folder_b.join(&name);
        std::fs::write(&path_a, body).unwrap();
        std::fs::write(&path_b, body).unwrap();
        (
            dir,
            path_a,
            path_b,
            len,
            sha_lower,
            super::CatalogCache::new_multi_path(),
        )
    }

    #[test]
    fn standalone_catalog_cache_retains_multi_folder_entries_across_a_b_a_and_metadata_changes() {
        use std::time::{Duration, SystemTime};

        fn assert_send_sync<T: Send + Sync + Default>() {}
        assert_send_sync::<super::Catalog>();
        assert!(
            std::ptr::eq(super::shared_catalog(), super::shared_catalog()),
            "shared_catalog returns a single process-wide Catalog instance"
        );

        let (_dir, path_a, path_b, len, sha, cache) = two_folder_cache_fixture();

        assert_eq!(
            scan_multi_key(&cache, &path_a, len, &sha),
            (super::ModelInstallState::Verified, 1),
            "cold scan A verifies once"
        );
        assert_eq!(
            scan_multi_key(&cache, &path_b, len, &sha),
            (super::ModelInstallState::Verified, 1),
            "cold scan B verifies once"
        );
        assert_eq!(
            scan_multi_key(&cache, &path_a, len, &sha.to_ascii_uppercase()),
            (super::ModelInstallState::Verified, 0),
            "A stays cached after scanning B (case-insensitive digest)"
        );
        assert_eq!(
            scan_multi_key(&cache, &path_b, len, &sha),
            (super::ModelInstallState::Verified, 0),
            "B stays cached after re-scanning A"
        );

        let old_mtime = std::fs::metadata(&path_a).unwrap().modified().unwrap();
        let shifted = old_mtime
            .checked_add(Duration::from_secs(5))
            .unwrap_or(SystemTime::UNIX_EPOCH);
        std::fs::OpenOptions::new()
            .write(true)
            .open(&path_a)
            .unwrap()
            .set_modified(shifted)
            .unwrap();
        assert_eq!(
            scan_multi_key(&cache, &path_a, len, &sha),
            (super::ModelInstallState::Verified, 1),
            "mtime shift on A re-verifies A"
        );
        assert_eq!(
            scan_multi_key(&cache, &path_b, len, &sha),
            (super::ModelInstallState::Verified, 0),
            "B remains cached when A mtime shifts"
        );

        std::fs::remove_file(&path_a).unwrap();
        assert_eq!(
            scan_multi_key(&cache, &path_a, len, &sha),
            (super::ModelInstallState::Missing, 1),
            "removed A reports Missing"
        );
        assert_eq!(
            scan_multi_key(&cache, &path_b, len, &sha),
            (super::ModelInstallState::Verified, 0),
            "B remains cached when A is removed"
        );
    }

    #[test]
    fn standalone_catalog_cache_reverifies_affected_key_on_instability_and_expected_changes() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::{Duration, SystemTime};

        let (_dir, path_a, path_b, len, sha, cache) = two_folder_cache_fixture();
        assert_eq!(
            scan_multi_key(&cache, &path_a, len, &sha),
            (super::ModelInstallState::Verified, 1),
            "seed A"
        );
        assert_eq!(
            scan_multi_key(&cache, &path_b, len, &sha),
            (super::ModelInstallState::Verified, 1),
            "seed B"
        );

        let t1 = SystemTime::UNIX_EPOCH + Duration::from_secs(10);
        let t2 = SystemTime::UNIX_EPOCH + Duration::from_secs(20);
        let step = AtomicUsize::new(0);
        let unstable = cache.verify_with(
            SpeechModel::WhisperLargeV3Turbo,
            &path_a,
            len,
            &sha,
            &|_| {
                if step.fetch_add(1, Ordering::SeqCst) == 0 {
                    Some(super::FileSignature { len, modified: t1 })
                } else {
                    Some(super::FileSignature { len, modified: t2 })
                }
            },
            &|_, _, _| super::ModelInstallState::Verified,
        );
        assert_eq!(
            unstable,
            super::ModelInstallState::Verified,
            "unstable metadata returns cold verifier state without remapping"
        );
        assert_eq!(
            scan_multi_key(&cache, &path_a, len, &sha),
            (super::ModelInstallState::Verified, 1),
            "unstable metadata evicted A so next scan re-verifies"
        );
        assert_eq!(
            scan_multi_key(&cache, &path_b, len, &sha),
            (super::ModelInstallState::Verified, 0),
            "unstable metadata on A preserves B"
        );

        assert_eq!(
            scan_multi_key(&cache, &path_a, len + 1, &sha),
            (super::ModelInstallState::Invalid, 1),
            "changed expected bytes re-verifies and fails closed"
        );
        assert_eq!(
            scan_multi_key(&cache, &path_b, len, &sha),
            (super::ModelInstallState::Verified, 0),
            "B remains cached when A checked with different expected bytes"
        );
        assert_eq!(
            scan_multi_key(&cache, &path_a, len, &sha),
            (super::ModelInstallState::Verified, 1),
            "A re-verifies after expected-bytes eviction"
        );
        assert_eq!(
            scan_multi_key(&cache, &path_a, len, &"0".repeat(64)),
            (super::ModelInstallState::Invalid, 1),
            "changed expected digest re-verifies and fails closed"
        );
        assert_eq!(
            scan_multi_key(&cache, &path_b, len, &sha),
            (super::ModelInstallState::Verified, 0),
            "B remains cached when A checked with different expected digest"
        );
    }

    #[test]
    fn download_source_choices_preserve_pinned_bytes_and_sha256() {
        let mirror = "https://mirror.example.test/models/custom.gguf";
        for model in SpeechModel::ALL {
            let spec = model.spec();
            let default_source = super::Catalog::source_for_spec(&spec, None);
            assert_eq!(
                default_source,
                model.source(),
                "{model}: default source matches pinned SpeechModel::source()"
            );

            let mirror_source = super::Catalog::source_for_spec(&spec, Some(mirror));
            assert_eq!(
                mirror_source.url, mirror,
                "{model}: mirror overrides download URL"
            );
            assert_eq!(
                mirror_source.bytes, spec.bytes,
                "{model}: mirror preserves pinned byte length"
            );
            assert_eq!(
                mirror_source.sha256, spec.sha256,
                "{model}: mirror preserves pinned SHA-256"
            );
        }
    }

    fn synthetic_parakeet_catalog(body: &[u8]) -> (super::Catalog, u64) {
        use std::collections::BTreeMap;

        use sha2::{Digest as _, Sha256};

        let len = u64::try_from(body.len()).unwrap();
        let sha = format!("{:x}", Sha256::digest(body));
        let mut digests = BTreeMap::new();
        let _prev = digests.insert(SpeechModel::ParakeetTdt06bV3, (len, sha));
        (super::Catalog::with_test_digests(digests), len)
    }

    #[test]
    fn standalone_download_reports_full_receipt_before_promotion_and_returns_verified_target() {
        let dir = TempDir::new().unwrap();
        let body = b"verified-standalone-parakeet-bytes";
        let (catalog, len) = synthetic_parakeet_catalog(body);
        let filename = SpeechModel::ParakeetTdt06bV3.spec().filename;
        let folder = dir.path().join("models");
        std::fs::create_dir_all(&folder).unwrap();
        let target = folder.join(&filename);
        let old_target = b"previous-target-contents-preserved";
        std::fs::write(&target, old_target).unwrap();

        let saw_full_with_old = Arc::new(std::sync::Mutex::new(false));
        let saw_clone = Arc::clone(&saw_full_with_old);
        let target_for_cb = target.clone();
        let good_dl = ScriptedDownloader {
            reply: Ok(body.to_vec()),
        };
        let promoted = catalog
            .download_model_with(
                SpeechModel::ParakeetTdt06bV3,
                &folder,
                None,
                &good_dl,
                |dl| {
                    assert_eq!(
                        dl,
                        super::Download {
                            model: SpeechModel::ParakeetTdt06bV3,
                            received_bytes: len,
                            total_bytes: len,
                        },
                        "full-receipt callback reports selected model and source.bytes"
                    );
                    assert_eq!(
                        std::fs::read(&target_for_cb).unwrap(),
                        old_target,
                        "old target is still present when 100% receipt fires before promotion"
                    );
                    *super::lock(&saw_clone) = true;
                },
            )
            .unwrap();
        assert_eq!(
            promoted, target,
            "standalone transfer returns named target path"
        );
        assert!(
            *super::lock(&saw_full_with_old),
            "full-receipt callback ran before promotion"
        );
        assert_eq!(
            std::fs::read(&target).unwrap(),
            body,
            "promoted target holds verified bytes"
        );
    }

    fn count_parakeet_scan(
        catalog: &super::Catalog,
        folder: &std::path::Path,
        target: &std::path::Path,
        sig: &super::FileSignature,
    ) -> (super::ModelInstallState, usize) {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let calls = AtomicUsize::new(0);
        let map = catalog.install_state_with(
            folder,
            |p| (p == target).then(|| sig.clone()),
            |p, b, s| {
                if p == target {
                    let _c = calls.fetch_add(1, Ordering::SeqCst);
                }
                super::speech_runtime::verify_file(p, b, s)
            },
        );
        (
            map[&SpeechModel::ParakeetTdt06bV3],
            calls.load(Ordering::SeqCst),
        )
    }

    #[test]
    fn standalone_download_failures_preserve_filesystem_and_seeded_cache() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::{Duration, SystemTime};

        let dir = TempDir::new().unwrap();
        let body = b"verified-standalone-parakeet-bytes";
        let (catalog, len) = synthetic_parakeet_catalog(body);
        let filename = SpeechModel::ParakeetTdt06bV3.spec().filename;
        let folder = dir.path().join("models");
        std::fs::create_dir_all(&folder).unwrap();
        let target = folder.join(&filename);
        std::fs::write(&target, body).unwrap();

        let sig = super::FileSignature {
            len,
            modified: SystemTime::UNIX_EPOCH + Duration::from_secs(777),
        };
        assert_eq!(
            count_parakeet_scan(&catalog, &folder, &target, &sig),
            (super::ModelInstallState::Verified, 1),
            "seeded with one scan"
        );

        let foreign_name = format!("{filename}.part.foreign");
        let foreign_path = folder.join(&foreign_name);
        let foreign_bytes = b"another-writer-partial";
        std::fs::write(&foreign_path, foreign_bytes).unwrap();
        let mut expected_names = vec![filename, foreign_name];
        expected_names.sort();

        let cases = [
            ("truncated body", Ok(body[..5].to_vec()), false),
            (
                "full-receipt checksum failure",
                Ok(vec![b'X'; body.len()]),
                true,
            ),
            (
                "downloader error",
                Err("synthetic transport error".to_string()),
                false,
            ),
        ];
        for (label, reply, expect_full) in cases {
            let dl = ScriptedDownloader { reply };
            let saw_full = AtomicBool::new(false);
            let err = catalog
                .download_model_with(SpeechModel::ParakeetTdt06bV3, &folder, None, &dl, |p| {
                    if p.received_bytes == p.total_bytes {
                        saw_full.store(true, Ordering::SeqCst);
                    }
                })
                .unwrap_err();
            assert!(!err.0.is_empty(), "{label}: returns non-empty PortError");
            assert_eq!(
                saw_full.load(Ordering::SeqCst),
                expect_full,
                "{label}: full receipt"
            );
            assert_eq!(
                sorted_dir_names(&folder),
                expected_names,
                "{label}: only own partial removed"
            );
            assert_eq!(
                std::fs::read(&target).unwrap(),
                body,
                "{label}: target untouched"
            );
            assert_eq!(
                std::fs::read(&foreign_path).unwrap(),
                foreign_bytes,
                "{label}: foreign partial untouched"
            );
        }

        assert_eq!(
            count_parakeet_scan(&catalog, &folder, &target, &sig),
            (super::ModelInstallState::Verified, 0),
            "checksum failure leaves seeded cache entry reusable without re-verifying"
        );
    }

    #[test]
    fn standalone_promotion_leaves_injected_engine_unchanged() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let body = b"verified-standalone-parakeet-bytes";
        let (catalog, _len) = synthetic_parakeet_catalog(body);
        let filename = SpeechModel::ParakeetTdt06bV3.spec().filename;
        let engine_dir = TempDir::new().unwrap();
        let event_count = Arc::new(AtomicUsize::new(0));
        let event_count_cb = Arc::clone(&event_count);
        let engine = Engine::with_adapters(
            EngineConfig {
                model_lifecycle: super::ModelLifecycle::Managed,
                lexicon: LexiconSource::None,
                ..EngineConfig::new(engine_dir.path())
            },
            stub_adapters,
            Arc::new(move |_| {
                let _n = event_count_cb.fetch_add(1, Ordering::SeqCst);
            }),
        );
        let _ready = engine.act(super::Action::New, "").unwrap();
        let _saved = engine.set_settings(engine.settings()).unwrap();
        let settings_path = engine_dir.path().join("settings.json");
        let settings_before = std::fs::read(&settings_path).unwrap();
        let status_before = engine.model_status();
        let events_before = event_count.load(Ordering::SeqCst);
        assert_eq!(events_before, 1, "engine event callback is wired");

        let engine_models = engine_dir.path().join("models");
        let good_dl = ScriptedDownloader {
            reply: Ok(body.to_vec()),
        };
        let promoted = catalog
            .download_model_with(
                SpeechModel::ParakeetTdt06bV3,
                &engine_models,
                None,
                &good_dl,
                |_| {},
            )
            .unwrap();
        assert_eq!(
            promoted,
            engine_models.join(&filename),
            "standalone download promotes into engine's models folder"
        );
        assert_eq!(
            engine.model_status(),
            status_before,
            "standalone promotion leaves injected engine model_status unchanged"
        );
        assert_eq!(
            std::fs::read(&settings_path).unwrap(),
            settings_before,
            "standalone promotion leaves settings.json bytes unchanged"
        );
        assert_eq!(
            event_count.load(Ordering::SeqCst),
            events_before,
            "standalone promotion emits no engine events"
        );
        let _rep = engine.shutdown();
    }

    fn count_whisper_scan(
        catalog: &super::Catalog,
        folder: &std::path::Path,
        target: &std::path::Path,
        sig: &super::FileSignature,
    ) -> (super::ModelInstallState, usize) {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let calls = AtomicUsize::new(0);
        let res = catalog.install_state_with(
            folder,
            |p| (p == target).then(|| sig.clone()),
            |p, b, s| {
                if p == target {
                    let _c = calls.fetch_add(1, Ordering::SeqCst);
                }
                super::speech_runtime::verify_file(p, b, s)
            },
        );
        (
            res[&SpeechModel::WhisperLargeV3Turbo],
            calls.load(Ordering::SeqCst),
        )
    }

    struct PromotionRaceFixture {
        _dir: TempDir,
        folder_a: std::path::PathBuf,
        folder_b: std::path::PathBuf,
        path_a: std::path::PathBuf,
        path_b: std::path::PathBuf,
        sig_a: super::FileSignature,
        sig_b: super::FileSignature,
        catalog: Arc<super::Catalog>,
        dl: ScriptedDownloader,
    }

    fn promotion_race_fixture() -> PromotionRaceFixture {
        use std::collections::BTreeMap;
        use std::time::{Duration, SystemTime};

        use sha2::{Digest as _, Sha256};

        let dir = TempDir::new().unwrap();
        let (folder_a, folder_b) = (dir.path().join("folder-a"), dir.path().join("folder-b"));
        std::fs::create_dir_all(&folder_a).unwrap();
        std::fs::create_dir_all(&folder_b).unwrap();
        let body = b"deterministic-promotion-payload";
        let len = u64::try_from(body.len()).unwrap();
        let model = SpeechModel::WhisperLargeV3Turbo;
        let name = model.spec().filename;
        let (path_a, path_b) = (folder_a.join(&name), folder_b.join(&name));
        std::fs::write(&path_a, body).unwrap();
        std::fs::write(&path_b, body).unwrap();
        let mut digests = BTreeMap::new();
        let _prev = digests.insert(model, (len, format!("{:x}", Sha256::digest(body))));
        PromotionRaceFixture {
            _dir: dir,
            folder_a,
            folder_b,
            path_a,
            path_b,
            sig_a: super::FileSignature {
                len,
                modified: SystemTime::UNIX_EPOCH
                    .checked_add(Duration::from_secs(101))
                    .unwrap(),
            },
            sig_b: super::FileSignature {
                len,
                modified: SystemTime::UNIX_EPOCH
                    .checked_add(Duration::from_secs(202))
                    .unwrap(),
            },
            catalog: Arc::new(super::Catalog::with_test_digests(digests)),
            dl: ScriptedDownloader {
                reply: Ok(body.to_vec()),
            },
        }
    }

    #[test]
    fn standalone_promotion_evicts_target_and_blocks_stale_pre_promotion_admission() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::mpsc;
        use std::time::Duration;

        let fx = promotion_race_fixture();
        let model = SpeechModel::WhisperLargeV3Turbo;
        let verified = super::ModelInstallState::Verified;

        assert_eq!(
            count_whisper_scan(&fx.catalog, &fx.folder_a, &fx.path_a, &fx.sig_a),
            (verified, 1),
            "seed A"
        );
        assert_eq!(
            count_whisper_scan(&fx.catalog, &fx.folder_b, &fx.path_b, &fx.sig_b),
            (verified, 1),
            "seed B"
        );
        assert_eq!(
            count_whisper_scan(&fx.catalog, &fx.folder_a, &fx.path_a, &fx.sig_a),
            (verified, 0),
            "A cached"
        );
        assert_eq!(
            count_whisper_scan(&fx.catalog, &fx.folder_b, &fx.path_b, &fx.sig_b),
            (verified, 0),
            "B cached"
        );

        assert_eq!(
            fx.catalog
                .download_model_with(model, &fx.folder_a, None, &fx.dl, |_| {})
                .unwrap(),
            fx.path_a,
            "first promotion evicts A"
        );
        assert_eq!(
            count_whisper_scan(&fx.catalog, &fx.folder_b, &fx.path_b, &fx.sig_b),
            (verified, 0),
            "B stays cached"
        );

        // Pause a cold scan of A after `after` observation and before admission; promote A; release scan.
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (cat_bg, fa_bg, pa_bg, sa_bg) = (
            Arc::clone(&fx.catalog),
            fx.folder_a.clone(),
            fx.path_a.clone(),
            fx.sig_a.clone(),
        );
        let bg_scan = std::thread::spawn(move || {
            let obs_calls = AtomicUsize::new(0);
            cat_bg.install_state_with(
                &fa_bg,
                |p| {
                    if p != pa_bg {
                        return None;
                    }
                    if obs_calls.fetch_add(1, Ordering::SeqCst) == 1 {
                        entered_tx.send(()).unwrap();
                        release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                    }
                    Some(sa_bg.clone())
                },
                super::speech_runtime::verify_file,
            )
        });

        entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(
            fx.catalog
                .download_model_with(model, &fx.folder_a, None, &fx.dl, |_| {})
                .unwrap(),
            fx.path_a,
            "promotion while scan paused returns path A"
        );
        release_tx.send(()).unwrap();
        assert_eq!(
            bg_scan.join().unwrap()[&model],
            verified,
            "released scan returned Verified"
        );

        assert_eq!(
            count_whisper_scan(&fx.catalog, &fx.folder_a, &fx.path_a, &fx.sig_a),
            (verified, 1),
            "target A must re-verify after promotion"
        );
        assert_eq!(
            count_whisper_scan(&fx.catalog, &fx.folder_b, &fx.path_b, &fx.sig_b),
            (verified, 0),
            "unrelated B stays cached"
        );
        assert_eq!(
            count_whisper_scan(&fx.catalog, &fx.folder_a, &fx.path_a, &fx.sig_a),
            (verified, 0),
            "post-promotion scan re-admits A"
        );
    }

    #[derive(Default)]
    struct BarrierFileState {
        syncs: Vec<String>,
        fail_sync_on: std::collections::BTreeSet<String>,
        panic_sync: bool,
        hold_sync_on: Option<String>,
        sync_entered: Option<std::sync::mpsc::Sender<()>>,
        sync_gate: Option<std::sync::mpsc::Receiver<()>>,
        hold_rename_to: Option<String>,
        rename_entered: Option<std::sync::mpsc::Sender<()>>,
        rename_gate: Option<std::sync::mpsc::Receiver<()>>,
        hold_remove_on: Option<String>,
        remove_entered: Option<std::sync::mpsc::Sender<()>>,
        remove_gate: Option<std::sync::mpsc::Receiver<()>>,
    }

    struct BarrierBackend {
        inner: super::DataDir,
        state: std::sync::Mutex<BarrierFileState>,
    }

    impl BarrierBackend {
        fn new(root: std::path::PathBuf) -> Arc<Self> {
            Arc::new(Self {
                inner: super::DataDir::new(root),
                state: std::sync::Mutex::default(),
            })
        }

        fn take_syncs(&self) -> Vec<String> {
            std::mem::take(&mut super::lock(&self.state).syncs)
        }
    }

    impl super::Files for BarrierBackend {
        fn read(&self, path: &str) -> Result<Vec<u8>, PortError> {
            self.inner.read(path)
        }

        fn write(&self, path: &str, bytes: &[u8]) -> Result<(), PortError> {
            self.inner.write(path, bytes)
        }

        fn list(&self, folder: &str) -> Result<Vec<String>, PortError> {
            self.inner.list(folder)
        }

        fn remove(&self, path: &str) -> Result<(), PortError> {
            let mut state = super::lock(&self.state);
            let wait = if state.hold_remove_on.as_deref() == Some(path) {
                state.hold_remove_on = None;
                let tx = state.remove_entered.take();
                let rx = state.remove_gate.take();
                Some((tx, rx))
            } else {
                None
            };
            drop(state);
            if let Some((Some(tx), Some(rx))) = wait {
                let _sent = tx.send(());
                let _opened = rx.recv_timeout(std::time::Duration::from_secs(5));
            }
            self.inner.remove(path)
        }

        fn append(&self, path: &str, bytes: &[u8]) -> Result<(), PortError> {
            self.inner.append(path, bytes)
        }

        fn rename(&self, from: &str, to: &str) -> Result<(), PortError> {
            let mut state = super::lock(&self.state);
            let wait = if state.hold_rename_to.as_deref() == Some(to) {
                state.hold_rename_to = None;
                let tx = state.rename_entered.take();
                let rx = state.rename_gate.take();
                Some((tx, rx))
            } else {
                None
            };
            drop(state);
            if let Some((Some(tx), Some(rx))) = wait {
                let _sent = tx.send(());
                let _opened = rx.recv_timeout(std::time::Duration::from_secs(5));
            }
            self.inner.rename(from, to)
        }

        fn reserve_partial(&self, target: &str) -> Result<Option<String>, PortError> {
            self.inner.reserve_partial(target)
        }

        fn sync(&self, path: &str) -> Result<(), PortError> {
            let (panic_now, wait, fail_now) = {
                let mut state = super::lock(&self.state);
                state.syncs.push(path.to_string());
                let panic_now = std::mem::take(&mut state.panic_sync);
                let wait = if state.hold_sync_on.as_deref() == Some(path) {
                    state.hold_sync_on = None;
                    let tx = state.sync_entered.take();
                    let rx = state.sync_gate.take();
                    Some((tx, rx))
                } else {
                    None
                };
                let fail_now = state.fail_sync_on.contains(path);
                (panic_now, wait, fail_now)
            };
            if let Some((Some(tx), Some(rx))) = wait {
                let _sent = tx.send(());
                let _opened = rx.recv_timeout(std::time::Duration::from_secs(5));
            }
            assert!(!panic_now, "test-local sync unwind");
            if fail_now {
                return Err(fail(format!("injected sync failure on {path}")));
            }
            self.inner.sync(path)
        }
    }

    impl crate::files::PersistenceBackend for BarrierBackend {
        fn root(&self) -> &std::path::Path {
            self.inner.root()
        }

        fn list_existing(&self, folder: &str) -> Result<Vec<String>, PortError> {
            self.inner.list_existing(folder)
        }

        fn path_is_file(&self, path: &std::path::Path) -> bool {
            path.is_file()
        }

        fn path_is_dir(&self, path: &std::path::Path) -> bool {
            path.is_dir()
        }
    }

    struct WritingStubEncoder {
        root: std::path::PathBuf,
    }

    impl Encoder for WritingStubEncoder {
        fn to_m4a(&self, _wav: &str, m4a: &str) -> Result<(), PortError> {
            let target = self.root.join(m4a);
            std::fs::write(target, b"encoded-m4a").map_err(fail)
        }
    }

    struct LoudStubRecorder {
        takes: Arc<std::sync::atomic::AtomicUsize>,
        closed: std::sync::Mutex<Vec<Captured>>,
    }

    impl Recorder for LoudStubRecorder {
        fn start(&self, _device: &str, _split_ms: u64) -> Result<String, PortError> {
            Ok("Fake Mic".to_string())
        }

        fn inputs(&self) -> Result<InputDevices, PortError> {
            Ok(InputDevices::new(Some("Fake Mic".to_string()), []))
        }

        fn stop(&self) -> Result<Captured, PortError> {
            Ok(Captured::new(vec![0.5; 16_000], 1, 16_000))
        }

        fn take_closed(&self) -> Vec<Captured> {
            let _prev = self.takes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            std::mem::take(&mut *super::lock(&self.closed))
        }

        fn on_split(&self, _notify: Arc<dyn Fn() + Send + Sync>) {}
    }

    struct ReadyTranscriber {
        loaded: Arc<std::sync::atomic::AtomicBool>,
        unloads: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl ReadyTranscriber {
        fn new(loaded: bool) -> Self {
            Self {
                loaded: Arc::new(std::sync::atomic::AtomicBool::new(loaded)),
                unloads: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            }
        }
    }

    impl Transcriber for ReadyTranscriber {
        fn active_model(&self) -> SpeechModel {
            SpeechModel::WhisperLargeV3Turbo
        }

        fn missing_model(&self) -> Option<String> {
            None
        }

        fn is_loaded(&self) -> bool {
            self.loaded.load(std::sync::atomic::Ordering::SeqCst)
        }

        fn warm(&self) -> Result<(), PortError> {
            self.loaded.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }

        fn transcribe(
            &self,
            _samples: &[f32],
            _hint: &TranscribeHint,
        ) -> Result<Transcription, PortError> {
            Ok(Transcription::Untimed("hello world".to_string()))
        }

        fn transcribe_loaded(
            &self,
            _samples: &[f32],
            _hint: &TranscribeHint,
        ) -> Result<Transcription, PortError> {
            Ok(Transcription::Untimed("hello world".to_string()))
        }

        fn release(&self) -> bool {
            self.loaded.swap(false, std::sync::atomic::Ordering::SeqCst)
        }

        fn unload(&self) -> bool {
            let _prev = self
                .unloads
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.loaded.swap(false, std::sync::atomic::Ordering::SeqCst)
        }
    }

    struct MissingUntilWritten {
        path: std::path::PathBuf,
        warm_entered: std::sync::Mutex<Option<std::sync::mpsc::Sender<()>>>,
        warm_gate: std::sync::Mutex<Option<std::sync::mpsc::Receiver<()>>>,
    }

    impl Transcriber for MissingUntilWritten {
        fn active_model(&self) -> SpeechModel {
            SpeechModel::WhisperLargeV3Turbo
        }
        fn missing_model(&self) -> Option<String> {
            (!self.path.is_file()).then(|| self.path.display().to_string())
        }
        fn is_loaded(&self) -> bool {
            false
        }
        fn warm(&self) -> Result<(), PortError> {
            if let Some(tx) = super::lock(&self.warm_entered).take() {
                let _sent = tx.send(());
            }
            if let Some(rx) = super::lock(&self.warm_gate).take() {
                let _opened = rx.recv_timeout(std::time::Duration::from_secs(5));
            }
            Ok(())
        }
        fn transcribe(&self, _: &[f32], _: &TranscribeHint) -> Result<Transcription, PortError> {
            Ok(Transcription::Untimed(String::new()))
        }
        fn transcribe_loaded(
            &self,
            _: &[f32],
            _: &TranscribeHint,
        ) -> Result<Transcription, PortError> {
            Ok(Transcription::Untimed(String::new()))
        }
        fn release(&self) -> bool {
            false
        }
        fn unload(&self) -> bool {
            false
        }
    }

    struct TrackingWarmer {
        warms: Arc<std::sync::atomic::AtomicUsize>,
        releases: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl Warmer for TrackingWarmer {
        fn warm(&self, _model: &str) -> Result<(), PortError> {
            let _prev = self.warms.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }

        fn release(&self, _model: &str) -> Result<(), PortError> {
            let _prev = self
                .releases
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }
    }

    fn noop_event(_: super::Event) {}

    fn tracked_barrier(backend: &Arc<BarrierBackend>) -> crate::files::TrackedFiles {
        let cloned = Arc::clone(backend);
        let dyn_backend: Arc<dyn crate::files::PersistenceBackend> = cloned;
        crate::files::TrackedFiles::new(dyn_backend)
    }

    fn wait_until_lib(timeout: std::time::Duration, mut pred: impl FnMut() -> bool) {
        let deadline = std::time::Instant::now()
            .checked_add(timeout)
            .unwrap_or_else(std::time::Instant::now);
        while !pred() {
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for engine condition"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    fn spawn_capturing(
        slot: &Arc<std::sync::Mutex<Option<std::thread::JoinHandle<()>>>>,
    ) -> impl FnOnce(
        std::thread::Builder,
        Box<dyn FnOnce() + Send>,
    ) -> std::io::Result<std::thread::JoinHandle<()>> {
        let slot = Arc::clone(slot);
        move |b, f| {
            let h = b.spawn(f)?;
            *super::lock(&slot) = Some(h);
            std::thread::Builder::new().spawn(|| {})
        }
    }

    #[test]
    fn jobs_send_with_retains_obsolete_segment_blocker_across_post_backend_gap() {
        use std::sync::atomic::Ordering;
        use std::sync::mpsc;
        use std::time::Duration;

        let dir = TempDir::new().unwrap();
        let backend = BarrierBackend::new(dir.path().to_path_buf());
        let (engine, _rx) = build_barrier_library_engine(&dir, &backend);
        assert!(engine.input_devices().is_ok(), "recorder inputs covered");
        assert!(
            engine.unload_model().unwrap(),
            "transcriber release covered"
        );
        engine.load_model().unwrap();

        let _rec = engine.record().unwrap();
        let _ready = engine.discard().unwrap();
        let mut scratch = super::Dictation::default();
        let scratch_ports = super::Ports {
            transcriber: &PresentStub,
            ..engine.0.ports()
        };
        scratch.new_session(&scratch_ports).unwrap();
        scratch.record(&scratch_ports).unwrap();
        let obsolete_segment = scratch.pause(&scratch_ports).unwrap().unwrap();

        let (entered_tx, entered_rx) = mpsc::channel();
        let (gate_tx, gate_rx) = mpsc::channel();
        let handle_slot = Arc::default();
        engine
            .0
            .queue
            .send_with_hook(obsolete_segment, spawn_capturing(&handle_slot), move || {
                let _sent = entered_tx.send(());
                let _opened = gate_rx.recv_timeout(Duration::from_secs(5));
            })
            .unwrap();

        entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(
            engine.0.speech_jobs.load(Ordering::SeqCst),
            0,
            "SpeechJobGuard already ended at backend completion"
        );
        assert_eq!(
            (engine.state().phase, engine.state().pending),
            (super::Phase::Ready, 0),
            "Dictation itself has no pending segments after Discard"
        );
        assert_eq!(
            engine.update_install_blockers(),
            vec![super::UpdateBlocker::Transcription],
            "obsolete Segment still blocks install across the post-backend completion gap"
        );
        assert_eq!(
            engine.try_begin_update_install().unwrap_err(),
            super::UpdateInstallError::Busy(vec![super::UpdateBlocker::Transcription]),
            "try_begin_update_install refuses during post-backend gap"
        );
        gate_tx.send(()).unwrap();
        super::lock(&handle_slot).take().unwrap().join().unwrap();
        assert!(
            engine.update_install_blockers().is_empty(),
            "blocker clears after completion finishes"
        );
        let permit = engine.try_begin_update_install().unwrap();
        assert!(
            engine.cancel_update_install(&permit),
            "cancel reopens admission"
        );
        // Download worker accounting reports SpeechModelDownload even when Dictation's own
        // download flag is idle (e.g. between Dictation::complete and worker retirement).
        {
            let _dl_guard =
                super::InstallWorkGuard::new(Arc::clone(&engine.0), super::JobKind::Download);
            assert_eq!(
                engine.update_install_blockers(),
                vec![super::UpdateBlocker::SpeechModelDownload],
                "download worker counter alone reports SpeechModelDownload"
            );
        }
        assert!(
            engine.update_install_blockers().is_empty(),
            "dropping download worker guard clears SpeechModelDownload"
        );
        let _rep = engine.shutdown();
    }

    #[test]
    fn jobs_send_with_chains_download_to_warm_without_idle_gap() {
        use std::sync::mpsc;
        use std::time::Duration;

        let dl_dir = TempDir::new().unwrap();
        let body = b"chained-model-bytes";
        let sha = {
            use sha2::{Digest as _, Sha256};
            format!("{:x}", Sha256::digest(body))
        };
        let source = super::Source {
            url: "https://example.invalid/chained.gguf".to_string(),
            bytes: u64::try_from(body.len()).unwrap(),
            sha256: sha,
        };
        let target_path = dl_dir
            .path()
            .join(SpeechModel::WhisperLargeV3Turbo.spec().filename);
        let (warm_entered_tx, warm_entered_rx) = mpsc::channel();
        let (warm_gate_tx, warm_gate_rx) = mpsc::channel();

        let probe = MissingUntilWritten {
            path: target_path.clone(),
            warm_entered: std::sync::Mutex::new(None),
            warm_gate: std::sync::Mutex::new(None),
        };
        assert!(!probe.is_loaded(), "cover helper");
        assert!(probe.warm().is_ok(), "cover helper");
        assert!(
            probe.transcribe(&[], &TranscribeHint::default()).is_ok(),
            "cover helper"
        );
        assert!(
            probe
                .transcribe_loaded(&[], &TranscribeHint::default())
                .is_ok(),
            "cover helper"
        );
        assert!(!probe.release(), "cover helper");
        assert!(!probe.unload(), "cover helper");

        let engine_chain = Engine::with_adapters_and_source(
            EngineConfig {
                model: ModelSource::Catalog,
                model_lifecycle: super::ModelLifecycle::Eager,
                lexicon: LexiconSource::None,
                ..EngineConfig::new(dl_dir.path())
            },
            source,
            |_level| Adapters {
                recorder: Box::new(StubAdapters),
                transcriber: Box::new(MissingUntilWritten {
                    path: target_path,
                    warm_entered: std::sync::Mutex::new(Some(warm_entered_tx)),
                    warm_gate: std::sync::Mutex::new(Some(warm_gate_rx)),
                }),
                downloader: Box::new(ScriptedDownloader {
                    reply: Ok(body.to_vec()),
                }),
                clock: Box::new(StubAdapters),
                encoder: Box::new(StubAdapters),
                summarizer: Box::new(StubAdapters),
                cleaner: Box::new(StubAdapters),
                warmer: Arc::new(StubAdapters),
            },
            Arc::new(|_| {}),
        );

        warm_entered_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        assert_eq!(
            engine_chain.update_install_blockers(),
            vec![super::UpdateBlocker::SpeechModelLifecycle],
            "chained Warm holds SpeechModelLifecycle blocker immediately after Download"
        );
        warm_gate_tx.send(()).unwrap();
        wait_until_lib(Duration::from_secs(5), || {
            engine_chain.update_install_blockers().is_empty()
        });
        assert!(
            engine_chain.try_begin_update_install().is_ok(),
            "install succeeds after chained Warm completes"
        );
        let _rep = engine_chain.shutdown();
    }

    #[test]
    fn jobs_send_with_retires_spawn_failure_and_unwind_reservations_for_retry() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Duration;

        let dir = TempDir::new().unwrap();
        let panic_event = Arc::new(AtomicBool::new(false));
        let panic_event_cb = Arc::clone(&panic_event);
        let engine = Engine::with_adapters(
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
            Arc::new(move |_| {
                assert!(
                    !panic_event_cb.swap(false, Ordering::SeqCst),
                    "test-local event callback unwind while session lock held"
                );
            }),
        );

        let mut scratch = super::Dictation::default();
        let scratch_ports = super::Ports {
            transcriber: &PresentStub,
            ..engine.0.ports()
        };
        scratch.new_session(&scratch_ports).unwrap();
        scratch.record(&scratch_ports).unwrap();
        let seg_job = scratch.pause(&scratch_ports).unwrap().unwrap();
        let _ready = engine.act(super::Action::New, "").unwrap();

        // Spawn failure while session lock is already held on the calling thread must
        // not deadlock and must clear install-work accounting so install can succeed.
        let held = super::lock(&engine.0.session);
        let err = engine
            .0
            .queue
            .send_with(seg_job.clone(), |_, _| {
                Err(std::io::Error::other("spawn failed"))
            })
            .unwrap_err();
        assert!(err.0.contains("spawn failed"), "spawn error surfaced");
        drop(held);
        assert!(
            engine.update_install_blockers().is_empty(),
            "spawn failure cleared Transcription blocker"
        );
        let permit = engine.try_begin_update_install().unwrap();
        assert!(
            engine.cancel_update_install(&permit),
            "retry succeeds after spawn failure"
        );

        // Worker unwind in after_backend (outside session lock) clears blocker cleanly.
        let unwind_handle = Arc::default();
        let unwind_hook = || panic!("test-local after_backend unwind");
        engine
            .0
            .queue
            .send_with_hook(
                seg_job.clone(),
                spawn_capturing(&unwind_handle),
                unwind_hook,
            )
            .unwrap();
        assert!(
            super::lock(&unwind_handle).take().unwrap().join().is_err(),
            "after_backend worker unwound"
        );
        assert!(
            engine.update_install_blockers().is_empty(),
            "after_backend unwind cleared Transcription blocker"
        );

        // Worker unwind inside events callback while session lock IS held must not
        // deadlock on InstallWorkGuard::drop and must clear blocker for retry.
        panic_event.store(true, Ordering::SeqCst);
        let ev_handle = Arc::default();
        engine
            .0
            .queue
            .send_with(seg_job, spawn_capturing(&ev_handle))
            .unwrap();
        assert!(
            super::lock(&ev_handle).take().unwrap().join().is_err(),
            "event-callback worker unwound"
        );
        wait_until_lib(Duration::from_secs(5), || {
            engine.update_install_blockers().is_empty()
        });
        assert!(
            engine.try_begin_update_install().is_ok(),
            "install succeeds after unwind cleanup"
        );
        let _rep = engine.shutdown();
    }

    fn build_barrier_library_engine(
        dir: &TempDir,
        backend: &Arc<BarrierBackend>,
    ) -> (Engine, std::sync::mpsc::Receiver<super::Event>) {
        let root = dir.path().to_path_buf();
        let (ev_tx, ev_rx) = std::sync::mpsc::channel();
        let ev_tx = std::sync::Mutex::new(ev_tx);
        let engine = Engine::with_adapters_internal(
            EngineConfig {
                model: ModelSource::Local {
                    model: SpeechModel::WhisperLargeV3Turbo,
                    path: dir.path().join("model.gguf"),
                },
                model_lifecycle: super::ModelLifecycle::Managed,
                library: true,
                library_summaries: true,
                summary_model: "gemma3:4b".to_string(),
                lexicon: LexiconSource::None,
                ..EngineConfig::new(dir.path())
            },
            tracked_barrier(backend),
            None,
            None,
            None,
            move |_level| Adapters {
                recorder: Box::new(LoudStubRecorder {
                    takes: Arc::default(),
                    closed: std::sync::Mutex::default(),
                }),
                transcriber: Box::new(ReadyTranscriber::new(true)),
                downloader: Box::new(StubAdapters),
                clock: Box::new(StubAdapters),
                encoder: Box::new(WritingStubEncoder { root }),
                summarizer: Box::new(StubAdapters),
                cleaner: Box::new(StubAdapters),
                warmer: Arc::new(StubAdapters),
            },
            Arc::new(move |e| {
                let _sent = super::lock(&ev_tx).send(e);
            }),
        );
        (engine, ev_rx)
    }

    #[test]
    fn try_begin_update_install_holds_encode_and_summary_writes_and_retries_exact_residuals() {
        use std::sync::mpsc;
        use std::time::Duration;

        use super::Files as _;

        let dir = TempDir::new().unwrap();
        let backend = BarrierBackend::new(dir.path().to_path_buf());
        assert_eq!(
            backend.list("models").unwrap(),
            Vec::<String>::new(),
            "list"
        );
        let rp = backend.reserve_partial("models/x").unwrap().unwrap();
        backend.append(&rp, b"1").unwrap();
        backend.remove(&rp).unwrap();

        let (engine, _ev_rx) = build_barrier_library_engine(&dir, &backend);
        let empty_permit = engine.try_begin_update_install().unwrap();
        assert!(
            backend.take_syncs().is_empty(),
            "empty dirty set performs zero syncs"
        );
        assert!(
            engine.cancel_update_install(&empty_permit),
            "cancel empty permit"
        );

        let mut s = engine.settings();
        s.auto_check_updates = true;
        let _saved = engine.set_settings(s).unwrap();

        let entry_id = "20261026-140309";
        let wav_path = format!("library/{entry_id}/audio.wav");
        let entry_json = format!("library/{entry_id}/entry.json");
        let (rem_entered_tx, rem_entered_rx) = mpsc::channel();
        let (rem_gate_tx, rem_gate_rx) = mpsc::channel();
        let (ren_entered_tx, ren_entered_rx) = mpsc::channel();
        let (ren_gate_tx, ren_gate_rx) = mpsc::channel();
        {
            let mut st = super::lock(&backend.state);
            st.hold_remove_on = Some(wav_path);
            st.remove_entered = Some(rem_entered_tx);
            st.remove_gate = Some(rem_gate_rx);
            st.hold_rename_to = Some(entry_json.clone());
            st.rename_entered = Some(ren_entered_tx);
            st.rename_gate = Some(ren_gate_rx);
        }

        let _rec = engine.record().unwrap();
        let stop_handle = std::thread::spawn({
            let eng = engine.clone();
            move || eng.stop_and_wait(Duration::from_secs(5))
        });
        ren_entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let (sum_ren_entered_tx, sum_ren_entered_rx) = mpsc::channel();
        let (sum_ren_gate_tx, sum_ren_gate_rx) = mpsc::channel();
        {
            let mut st = super::lock(&backend.state);
            st.hold_rename_to = Some(entry_json);
            st.rename_entered = Some(sum_ren_entered_tx);
            st.rename_gate = Some(sum_ren_gate_rx);
        }
        ren_gate_tx.send(()).unwrap();
        assert_eq!(
            stop_handle.join().unwrap().unwrap(),
            "hello world",
            "dictation finished"
        );

        rem_entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        sum_ren_entered_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        assert_eq!(
            engine.update_install_blockers(),
            vec![
                super::UpdateBlocker::LibraryAudioEncode,
                super::UpdateBlocker::LibraryTitleSummary,
            ],
            "Encode and Summary hold blockers through their completion writes"
        );
        assert_eq!(
            engine.try_begin_update_install().unwrap_err(),
            super::UpdateInstallError::Busy(vec![
                super::UpdateBlocker::LibraryAudioEncode,
                super::UpdateBlocker::LibraryTitleSummary,
            ]),
            "Busy attempt refuses without syncing"
        );
        assert!(
            backend.take_syncs().is_empty(),
            "Busy attempt performs zero syncs"
        );

        rem_gate_tx.send(()).unwrap();
        sum_ren_gate_tx.send(()).unwrap();
        wait_until_lib(Duration::from_secs(5), || {
            engine.update_install_blockers().is_empty()
        });

        verify_residual_flush_retries(&engine, &backend, entry_id);
        let _rep = engine.shutdown();
    }

    fn verify_residual_flush_retries(engine: &Engine, backend: &BarrierBackend, entry_id: &str) {
        let _fail_settings = super::lock(&backend.state)
            .fail_sync_on
            .insert("settings.json".to_string());
        assert_eq!(
            engine.try_begin_update_install().unwrap_err(),
            super::UpdateInstallError::FlushFailed,
            "sync failure returns FlushFailed"
        );
        assert!(
            engine.update_install_blockers().is_empty(),
            "update_install_blockers never replays FlushFailed"
        );
        assert_eq!(
            backend.take_syncs(),
            vec![
                format!("library/{entry_id}/audio.m4a"),
                format!("library/{entry_id}/entry.json"),
                format!("library/{entry_id}/transcript.txt"),
                "settings.json".to_string(),
            ],
            "files synced in order before dirs; removed audio.wav retired"
        );
        assert!(
            engine.act(super::Action::New, "").is_ok(),
            "FlushFailed released reservation"
        );

        {
            let mut st = super::lock(&backend.state);
            st.fail_sync_on.clear();
            let _fail_lib = st.fail_sync_on.insert("library".to_string());
        }
        assert_eq!(
            engine.try_begin_update_install().unwrap_err(),
            super::UpdateInstallError::FlushFailed,
            "second flush fails on library dir"
        );
        assert_eq!(
            backend.take_syncs(),
            vec![
                "settings.json".to_string(),
                format!("library/{entry_id}"),
                "library".to_string(),
            ],
            "retry syncs exact residual file and child dir before failing parent"
        );

        {
            let mut st = super::lock(&backend.state);
            st.fail_sync_on.clear();
            st.panic_sync = true;
        }
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _res = engine.try_begin_update_install();
        }));
        assert!(panicked.is_err(), "sync unwind observed");
        assert_eq!(
            backend.take_syncs(),
            vec!["library".to_string()],
            "panicking sync did not clear library dir"
        );

        let granted = engine.try_begin_update_install().unwrap();
        assert_eq!(
            backend.take_syncs(),
            vec!["library".to_string(), String::new()],
            "final retry syncs exact residual directories children before ancestors"
        );
        assert!(
            engine.cancel_update_install(&granted),
            "cancel granted permit"
        );
        let _clean = engine.try_begin_update_install().unwrap();
        assert!(
            backend.take_syncs().is_empty(),
            "post-flush retry performs zero syncs"
        );
    }

    fn verify_held_sync_exclusion(
        engine_a: &Engine,
        backend_a: &BarrierBackend,
        dir_a: &TempDir,
        stale_permit: &super::UpdateInstallPermit,
    ) {
        use std::sync::mpsc;
        use std::time::Duration;

        let mut s = engine_a.settings();
        s.copy_sound = false;
        let _saved = engine_a.set_settings(s).unwrap();
        let (sync_entered_tx, sync_entered_rx) = mpsc::channel();
        let (sync_gate_tx, sync_gate_rx) = mpsc::channel();
        {
            let mut st = super::lock(&backend_a.state);
            st.hold_sync_on = Some("settings.json".to_string());
            st.sync_entered = Some(sync_entered_tx);
            st.sync_gate = Some(sync_gate_rx);
        }
        let eng_flush = engine_a.clone();
        let flush_thread = std::thread::spawn(move || eng_flush.try_begin_update_install());
        sync_entered_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap();

        assert_eq!(
            engine_a.try_begin_update_install().unwrap_err(),
            super::UpdateInstallError::AlreadyReserved,
            "duplicate during Flushing rejected"
        );
        assert!(
            !engine_a.cancel_update_install(stale_permit),
            "stale permit cannot cancel during Flushing"
        );
        assert_eq!(
            engine_a.toggle().unwrap_err(),
            super::EngineError::UpdateInstallReserved,
            "toggle refused during Flushing"
        );
        assert_eq!(
            engine_a.press_pause().unwrap_err(),
            super::EngineError::UpdateInstallReserved,
            "press_pause refused during Flushing"
        );
        assert!(
            !dir_a.path().join("menubar-log.jsonl").exists(),
            "refused toggle/press_pause wrote no menubar log"
        );
        assert!(
            engine_a.library().is_empty() && !dir_a.path().join("library").exists(),
            "library() during Flushing lists empty without creating folder"
        );

        sync_gate_tx.send(()).unwrap();
        let permit_a2 = flush_thread.join().unwrap().unwrap();
        assert!(
            !engine_a.cancel_update_install(stale_permit),
            "stale permit cannot cancel attempt 2"
        );
        assert!(
            engine_a.cancel_update_install(&permit_a2),
            "matching permit_a2 cancels attempt 2"
        );
    }

    #[test]
    fn cancel_update_install_and_held_sync_exclusion_preserve_ownership() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let dir_a = TempDir::new().unwrap();
        let backend_a = BarrierBackend::new(dir_a.path().to_path_buf());
        let recorder_takes = Arc::new(AtomicUsize::new(0));
        let recorder_takes_a = Arc::clone(&recorder_takes);
        let engine_a = Engine::with_adapters_internal(
            EngineConfig {
                model: ModelSource::Local {
                    model: SpeechModel::WhisperLargeV3Turbo,
                    path: dir_a.path().join("model.gguf"),
                },
                model_lifecycle: super::ModelLifecycle::Managed,
                library: true,
                lexicon: LexiconSource::None,
                ..EngineConfig::new(dir_a.path())
            },
            tracked_barrier(&backend_a),
            None,
            None,
            None,
            move |_level| Adapters {
                recorder: Box::new(LoudStubRecorder {
                    takes: recorder_takes_a,
                    closed: std::sync::Mutex::new(vec![Captured::new(
                        vec![0.5; 16_000],
                        1,
                        16_000,
                    )]),
                }),
                transcriber: Box::new(ReadyTranscriber::new(true)),
                downloader: Box::new(StubAdapters),
                clock: Box::new(StubAdapters),
                encoder: Box::new(StubAdapters),
                summarizer: Box::new(StubAdapters),
                cleaner: Box::new(StubAdapters),
                warmer: Arc::new(StubAdapters),
            },
            Arc::new(noop_event),
        );
        let dir_b = TempDir::new().unwrap();
        let engine_b = Engine::with_adapters(
            EngineConfig {
                model_lifecycle: super::ModelLifecycle::Managed,
                lexicon: LexiconSource::None,
                ..EngineConfig::new(dir_b.path())
            },
            stub_adapters,
            Arc::new(noop_event),
        );

        let permit_a1 = {
            let permit_b = engine_b.try_begin_update_install().unwrap();
            let permit_a1 = engine_a.try_begin_update_install().unwrap();
            assert!(
                !engine_a.cancel_update_install(&permit_b),
                "foreign permit rejected"
            );
            assert_eq!(
                engine_a.act(super::Action::New, "").unwrap_err(),
                super::EngineError::UpdateInstallReserved,
                "foreign cancel left reservation held"
            );
            assert!(
                engine_a.cancel_update_install(&permit_a1),
                "matching permit cancels once"
            );
            assert!(
                !engine_a.cancel_update_install(&permit_a1),
                "second cancel on same permit returns false"
            );
            permit_a1
        };
        assert_eq!(
            engine_b.act(super::Action::New, "").unwrap_err(),
            super::EngineError::UpdateInstallReserved,
            "dropping permit does not reopen admission"
        );
        assert_eq!(
            engine_b.try_begin_update_install().unwrap_err(),
            super::UpdateInstallError::AlreadyReserved,
            "dropped permit still holds reservation"
        );
        let _rep_b = engine_b.shutdown();

        verify_held_sync_exclusion(&engine_a, &backend_a, &dir_a, &permit_a1);

        let _rec = engine_a.record().unwrap();
        super::lock(&engine_a.0.session).install_gate = super::InstallGate::Held { attempt_id: 77 };
        engine_a.0.handle_split();
        assert_eq!(
            recorder_takes.load(Ordering::SeqCst),
            0,
            "handle_split refuses to take_closed while reserved even if Recording"
        );
        super::lock(&engine_a.0.session).install_gate = super::InstallGate::Open;
        engine_a.0.handle_split();
        assert_eq!(
            recorder_takes.load(Ordering::SeqCst),
            1,
            "handle_split takes closed segment once reservation is open"
        );
        let _rep_a = engine_a.shutdown();
    }

    fn verify_lifecycle_waiters_refuse_on_wake(engine: &Engine) {
        use std::time::Duration;

        {
            let mut sess = super::lock(&engine.0.session);
            sess.releasing = true;
            sess.switching = true;
        }
        let load_waiter = std::thread::spawn({
            let eng = engine.clone();
            move || eng.load_model()
        });
        let settings_waiter = std::thread::spawn({
            let eng = engine.clone();
            let s = eng.settings();
            move || eng.set_settings(s)
        });
        std::thread::sleep(Duration::from_millis(20));
        {
            let mut sess = super::lock(&engine.0.session);
            sess.releasing = false;
            sess.switching = false;
            sess.install_gate = super::InstallGate::Held { attempt_id: 99 };
            engine.0.condvar.notify_all();
        }
        assert_eq!(
            load_waiter.join().unwrap(),
            Err(super::EngineError::UpdateInstallReserved),
            "load_model waiter refused on wake into reservation"
        );
        assert_eq!(
            settings_waiter.join().unwrap(),
            Err(super::EngineError::UpdateInstallReserved),
            "set_settings waiter refused on wake into reservation"
        );
        {
            let mut sess = super::lock(&engine.0.session);
            sess.install_gate = super::InstallGate::Open;
            sess.releasing = true;
            sess.switching = true;
        }
        let load_waiter_still_busy = std::thread::spawn({
            let eng = engine.clone();
            move || eng.load_model()
        });
        let settings_waiter_still_busy = std::thread::spawn({
            let eng = engine.clone();
            let s = eng.settings();
            move || eng.set_settings(s)
        });
        std::thread::sleep(Duration::from_millis(20));
        {
            let mut sess = super::lock(&engine.0.session);
            sess.install_gate = super::InstallGate::Held { attempt_id: 100 };
            engine.0.condvar.notify_all();
        }
        assert_eq!(
            load_waiter_still_busy.join().unwrap(),
            Err(super::EngineError::UpdateInstallReserved),
            "load_model waiter refused on wake even while releasing/switching remains set"
        );
        assert_eq!(
            settings_waiter_still_busy.join().unwrap(),
            Err(super::EngineError::UpdateInstallReserved),
            "set_settings waiter refused on wake even while switching remains set"
        );
        {
            let mut sess = super::lock(&engine.0.session);
            sess.releasing = false;
            sess.switching = false;
            sess.install_gate = super::InstallGate::Open;
        }
    }

    #[test]
    fn lifecycle_waiters_and_shutdown_during_held_sync_recheck_admission_and_cleanup() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::mpsc;
        use std::time::Duration;

        let dir = TempDir::new().unwrap();
        let backend = BarrierBackend::new(dir.path().to_path_buf());
        let transcriber = ReadyTranscriber::new(true);
        let unloads = Arc::clone(&transcriber.unloads);
        let warmer_warms = Arc::new(AtomicUsize::new(0));
        let warmer_warms_cb = Arc::clone(&warmer_warms);
        let warmer_releases = Arc::new(AtomicUsize::new(0));
        let warmer_releases_cb = Arc::clone(&warmer_releases);
        let engine = Engine::with_adapters_internal(
            EngineConfig {
                model: ModelSource::Local {
                    model: SpeechModel::WhisperLargeV3Turbo,
                    path: dir.path().join("model.gguf"),
                },
                model_lifecycle: super::ModelLifecycle::Managed,
                lexicon: LexiconSource::None,
                ..EngineConfig::new(dir.path())
            },
            tracked_barrier(&backend),
            None,
            None,
            None,
            move |_level| Adapters {
                recorder: Box::new(StubAdapters),
                transcriber: Box::new(transcriber),
                downloader: Box::new(StubAdapters),
                clock: Box::new(StubAdapters),
                encoder: Box::new(StubAdapters),
                summarizer: Box::new(StubAdapters),
                cleaner: Box::new(StubAdapters),
                warmer: Arc::new(TrackingWarmer {
                    warms: warmer_warms_cb,
                    releases: warmer_releases_cb,
                }),
            },
            Arc::new(noop_event),
        );

        verify_lifecycle_waiters_refuse_on_wake(&engine);

        let mut s = engine.settings();
        s.cleanup = true;
        s.cleanup_model = "gemma3:4b".to_string();
        let _saved = engine.set_settings(s).unwrap();
        wait_until_lib(Duration::from_secs(5), || {
            warmer_warms.load(Ordering::SeqCst) >= 1
        });
        let (sd_entered_tx, sd_entered_rx) = mpsc::channel();
        let (sd_gate_tx, sd_gate_rx) = mpsc::channel();
        {
            let mut st = super::lock(&backend.state);
            st.hold_sync_on = Some("settings.json".to_string());
            st.sync_entered = Some(sd_entered_tx);
            st.sync_gate = Some(sd_gate_rx);
        }
        let sd_flush_thread = std::thread::spawn({
            let eng = engine.clone();
            move || eng.try_begin_update_install()
        });
        sd_entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();

        let report = engine.shutdown();
        assert!(
            report.first && report.freed_model,
            "shutdown during held sync still runs transcriber unload"
        );
        assert_eq!(
            unloads.load(Ordering::SeqCst),
            1,
            "transcriber::unload called"
        );
        assert!(
            warmer_releases.load(Ordering::SeqCst) >= 1,
            "cleanup keep-warm model released"
        );
        assert_eq!(
            engine.act(super::Action::New, "").unwrap_err(),
            super::EngineError::ShutDown,
            "work rejected with ShutDown while invalidated sync drains"
        );
        assert_eq!(
            engine.try_begin_update_install().unwrap_err(),
            super::UpdateInstallError::ShutDown,
            "subsequent install attempt returns ShutDown"
        );

        sd_gate_tx.send(()).unwrap();
        assert_eq!(
            sd_flush_thread.join().unwrap().unwrap_err(),
            super::UpdateInstallError::ShutDown,
            "invalidated Flushing attempt returns ShutDown even when sync succeeds"
        );
    }
}
