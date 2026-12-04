//! Scriber's dictation engine: [`scriber_core`]'s session with the real
//! adapters around it, for any Rust app.
//!
//! [`Engine::open`] takes a data folder and a [`ModelSource`], downloads the
//! speech model when it is missing (reporting progress as [`Event::State`]),
//! warms it up, and then records, pauses, resumes and stops sessions
//! transcribed locally by whisper.cpp. Jobs (transcription, warm-up,
//! download) run on plain named std threads: there is no async runtime and
//! no Tauri. The Scriber desktop app (`apps/desktop/src-tauri`) is one thin
//! client over this crate.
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

mod claude;
mod claude_proc;
mod clock;
mod device;
mod editor;
mod encode;
pub mod extract;
mod files;
mod keystroke;
mod lexicon;
mod net;
mod ollama;
mod paste;
mod stream;
mod system_audio;
mod trash;
mod warm;
mod whisper;

use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use scriber_core::cleanup;
use scriber_core::dictation::{Dictation, Job};
use scriber_core::library;
use scriber_core::ports::{JobQueue, Library, Ports};
use scriber_core::settings;
use scriber_core::store::{LEARNED, MODEL_FOLDER, VOCABULARY};
use scriber_core::sync::lock;
use serde::Serialize;

pub use claude::{
    CLAUDE_MISSING, CLAUDE_MODEL, CLAUDE_REPLY_FORMAT, CLAUDE_RESTART_EVERY, CLAUDE_UNAVAILABLE,
    ClaudeChild, ClaudeLauncher, ClaudeSource, ClaudeSpawn, NoLauncher, claude_args,
};
pub use claude_proc::SystemLauncher;
pub use clock::LocalClock;
pub use device::CpalRecorder;
pub use editor::{OPEN, TextEditor};
pub use encode::{AFCONVERT, Afconvert};
pub use files::{DataDir, TrashFolder};
pub use keystroke::SystemPaster;
pub use lexicon::WordList;
pub use net::HttpDownloader;
pub use ollama::{
    CLEANUP_TIMEOUT, KEEP_ALIVE, KEEP_WARM_INTERVAL, NOTES_CONTEXT, NOTES_TIMEOUT,
    OLLAMA_CLOUD_PREFIX, OLLAMA_CLOUD_URL, Ollama, RELEASE_TIMEOUT, SUMMARY_TIMEOUT, SYSTEM_PROMPT,
    TAGS_TIMEOUT, WARM_TIMEOUT, installed_models, installed_models_with_auth,
};
pub use paste::{NoPaster, Paster};
pub use scriber_core::app_terms::AppTerm;
pub use scriber_core::dictation::{DictationError, ModelLifecycle};
pub use scriber_core::download::Source;
pub use scriber_core::menubar;
pub use scriber_core::model::{
    Action, CleanupBackend, Download, EntryExport, EntryKind, EntryRename, InputDevices,
    LibraryEntry, Phase, Settings, Snapshot,
};
pub use scriber_core::ports::{
    Captured, Cleaner, Clipboard, Clock, Downloader, Encoder, Files, LocalTime, Phrase, PortError,
    Recorder, Summarizer, Transcriber, fail,
};
pub use scriber_core::vocabulary::VocabularyOrder;
pub use stream::{STREAM_CHANNELS, STREAM_DEFAULT_LABEL, STREAM_SAMPLE_RATE, StreamRecorder};
pub use system_audio::{SYSTEM_AUDIO, SystemAudio};
pub use trash::to_trash;
pub use warm::Warmer;
pub use whisper::{DetailedPhrase, DetailedToken, Whisper, vad_spans};

use crate::claude::Claude;
use crate::warm::{KeepWarm, Route};

/// Where the speech model comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelSource {
    /// A ggml model file already on disk. Nothing is downloaded, and
    /// [`Engine::download_model`] is refused with
    /// [`DictationError::LocalModel`].
    Local(PathBuf),
    /// Downloaded into `settings.json`'s `model_folder` (the data folder's
    /// `models` when unset) when it is missing, and verified against the
    /// source's size and SHA-256; a mirror only needs its own URL.
    Download(Source),
}

impl Default for ModelSource {
    /// Whisper large-v3-turbo, downloaded from Hugging Face.
    fn default() -> Self {
        Self::Download(Source::default())
    }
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
    /// glossary (`vocabulary.txt`) and, for [`ModelSource::Download`], the
    /// model unless `settings.json`'s `model_folder` names another absolute
    /// folder.
    pub data_dir: PathBuf,
    /// Where the speech model comes from.
    pub model: ModelSource,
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
    /// ([`Engine::open_vocabulary`]) and shows a library entry's folder in
    /// the Finder ([`Engine::library_reveal`]); macOS's `open` ([`OPEN`]).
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
    /// How long after the clipboard write the paste into the app the user
    /// was using waits before posting ⌘V ([`menubar::PASTE_DELAY_MS`]).
    pub paste_delay: Duration,
    /// Where the `claude` CLI comes from when `settings.json` chooses the
    /// Claude cleanup backend (default [`ClaudeSource::Lookup`]);
    /// [`ClaudeSource::Off`] never starts it. Only the embedding app sets
    /// it: no setting names the program.
    pub claude: ClaudeSource,
}

impl EngineConfig {
    /// The default model ([`ModelLifecycle::Eager`]), downloaded into
    /// `data_dir`, no clipboard, no library (with [`Self::library_summaries`]
    /// on and [`DEFAULT_OLLAMA_URL`] and [`DEFAULT_SUMMARY_MODEL`] for when
    /// the library is turned on), no Ollama Cloud config, [`OPEN`] as the text
    /// editor, [`KEEP_WARM_INTERVAL`] between keep-alive renewals,
    /// [`LexiconSource::Bundled`] as the ordinary-word dictionary,
    /// [`VocabularyOrder::LearnedFirst`] as the glossary ordering,
    /// [`menubar::PASTE_DELAY_MS`] before a paste, and the `claude` CLI looked
    /// up ([`ClaudeSource::Lookup`]).
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
            model: ModelSource::default(),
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
            paste_delay: Duration::from_millis(menubar::PASTE_DELAY_MS),
            claude: ClaudeSource::Lookup,
        }
    }
}

/// The event name an app's bridge gives [`Event::OthersLevel`], a meeting's
/// system-audio level (beside the input level's `dictation-level`).
pub const OTHERS_LEVEL_EVENT: &str = "dictation-others-level";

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
    /// A meeting's system-audio level while recording, between 0 and 1, on
    /// the audio thread ([`others_level_sink`]).
    OthersLevel(f64),
    /// The session changed: on the caller's thread with the session lock held
    /// when a method answers a snapshot, or on a job (or scriber-split) thread
    /// with the lock held. The callback must never call engine methods that
    /// take the session lock (they would deadlock); [`Engine::model_status`]
    /// (which takes neither the session lock nor the backend context mutex,
    /// though presence probing may perform filesystem I/O) and
    /// [`Engine::set_ollama_cloud_key`] (which takes only the independent
    /// credential lock) are callback-safe exceptions.
    State(Snapshot),
}

/// Presence and residency of the selected speech model, reported by
/// [`Engine::model_status`] without taking the session lock or the backend's
/// context mutex.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelStatus {
    /// The raw path returned by [`Transcriber::missing_model`] when the
    /// selected speech model file is absent; `None` when the file is
    /// installed.
    pub missing_path: Option<String>,
    /// Whether the speech model context is currently resident in memory.
    pub loaded: bool,
    /// Whether this engine was opened with a [`ModelSource::Download`] source
    /// capable of explicit downloads.
    pub can_download: bool,
}

impl ModelStatus {
    /// Whether the selected speech model file is present on disk.
    #[must_use]
    pub fn is_installed(&self) -> bool {
        self.missing_path.is_none()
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
    /// Moves a library entry's folder to the Trash ([`to_trash`] for the
    /// user's).
    pub trash: TrashFolder,
    /// Pastes a finished transcript into the app the user was using
    /// ([`SystemPaster`] for the real keystroke, [`NoPaster`] for none).
    pub paster: Arc<dyn Paster + Send + Sync>,
    /// Starts the `claude` CLI for the Claude cleanup backend
    /// ([`SystemLauncher`] for the real one, [`NoLauncher`] for none).
    pub claude: Arc<dyn ClaudeLauncher + Send + Sync>,
    /// The Mac's system audio, a meeting's second track ([`SystemAudio`]
    /// for the real one); `None` refuses meetings.
    pub system_audio: Option<Box<dyn Recorder + Send + Sync>>,
}

/// A level sink that reports each level to `events` as [`Event::Level`].
pub fn level_sink(events: Arc<dyn Fn(Event) + Send + Sync>) -> LevelSink {
    Arc::new(move |l| events(Event::Level(l)))
}

/// A level sink that reports each level to `events` as
/// [`Event::OthersLevel`], for the system audio ([`SystemAudio::new`]).
pub fn others_level_sink(events: Arc<dyn Fn(Event) + Send + Sync>) -> LevelSink {
    Arc::new(move |l| events(Event::OthersLevel(l)))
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
                let previous = session.dictation.phase();
                let snapshot = session.dictation.complete(outcome, &ports);
                let cleanup = session.dictation.cleanup_outcome();
                paste::judge(&inner, session.finish_from, previous, &snapshot, cleanup);
                (inner.events)(Event::State(snapshot));
                inner.condvar.notify_all();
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
    /// Where the last Done or Retry came from, for the paste rule.
    finish_from: menubar::Finish,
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
    /// Whether this engine was opened with [`ModelSource::Download`].
    can_download: bool,
    /// Whether finished sessions are kept in the library.
    library: bool,
    /// Whether library entries may queue summary jobs.
    library_summaries: bool,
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
    /// The Claude cleanup backend and its session.
    claude: Arc<Claude>,
    /// The ordinary-word dictionary consulted by context jargon extraction and
    /// vocabulary learning, resolved once at open; `None` leaves those checks
    /// off.
    lexicon: Option<lexicon::WordList>,
    /// How long a paste waits after the copy ([`EngineConfig::paste_delay`]).
    paste_delay: Duration,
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
        self.backend(
            model,
            |claude| claude.clean(system, request),
            |ollama, model| ollama.clean(model, system, request),
        )
    }

    fn notes(&self, model: &str, system: &str, transcript: &str) -> Result<String, PortError> {
        self.backend(
            model,
            |claude| claude.notes(system, transcript),
            |ollama, model| ollama.notes(model, system, transcript),
        )
    }
}

impl Inner {
    /// Runs `claude` when the settings choose the Claude backend, else
    /// `ollama` with the adapters' cleaner and `model`, or with an Ollama
    /// Cloud client and its tag when `model` (or the default model, when it is
    /// empty) is an `ollama-cloud:` one.
    fn backend<T>(
        &self,
        model: &str,
        claude: impl FnOnce(&Claude) -> Result<T, PortError>,
        ollama: impl FnOnce(&dyn Cleaner, &str) -> Result<T, PortError>,
    ) -> Result<T, PortError> {
        if settings::load(&self.files).cleanup_backend == CleanupBackend::Claude {
            return claude(&self.claude);
        }
        let effective = if model.is_empty() {
            self.default_model.as_str()
        } else {
            model
        };
        let Some(tag) = effective.strip_prefix(OLLAMA_CLOUD_PREFIX) else {
            return ollama(&*self.adapters.cleaner, model);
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
        ollama(
            &Ollama::cloud_with_url(&self.ollama_cloud_url, tag, CLEANUP_TIMEOUT, &key),
            tag,
        )
    }
}

impl Inner {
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
        let ports = match &a.system_audio {
            Some(system) => ports.with_system_audio(&**system),
            None => ports,
        };
        if self.library {
            ports.with_library(Library {
                clock: &*a.clock,
                encoder: &*a.encoder,
                summarizer: self.library_summaries.then_some(&*a.summarizer),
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
    /// none; or the config's [`StreamRecorder`] when it has one), whisper.cpp
    /// and HTTPS. A previous session there is recovered: a finished one with
    /// its transcript, an unfinished one failed and waiting for [`Self::retry`].
    /// Under [`ModelLifecycle::Eager`] (the default), the model warms up, or
    /// for [`ModelSource::Download`] downloads first when missing, on a job
    /// thread; neither waits for the other or for this call. Under
    /// [`ModelLifecycle::Managed`], open recovers once against the real source
    /// without queuing a download or warm-up; the application owns residency
    /// through [`Self::download_model`], [`Self::load_model`] and
    /// [`Self::unload_model`].
    ///
    /// Threading: [`Event::State`] is delivered on the caller's thread with
    /// the session lock held when a method answers a snapshot, and on a job
    /// (or scriber-split) thread with the lock held otherwise, so `events`
    /// must not call engine methods that take the session lock (they would
    /// deadlock); forward the event to a channel instead. [`Self::model_status`]
    /// (which takes neither the session lock nor the backend context mutex,
    /// though presence probing may perform filesystem I/O) and
    /// [`Self::set_ollama_cloud_key`] (which takes only the independent
    /// credential lock) are safe to call from `events` (even during an active
    /// decode). [`Event::Level`] is delivered on the audio thread (for a
    /// [`StreamRecorder`], the thread that calls `push`, before `push` returns)
    /// and must return quickly; it must not block on the pusher.
    ///
    /// ```rust,no_run
    /// use std::sync::Arc;
    ///
    /// use scriber_engine::{Engine, EngineConfig, ModelSource};
    ///
    /// let mut config = EngineConfig::new("/path/to/data");
    /// config.model = ModelSource::Local("/path/to/ggml-large-v3-turbo.bin".into());
    /// let engine = Engine::open(config, Arc::new(|_event| {}));
    /// # drop(engine);
    /// ```
    pub fn open(config: EngineConfig, events: Arc<dyn Fn(Event) + Send + Sync>) -> Self {
        let transcriber = match &config.model {
            ModelSource::Local(path) => Whisper::new(path.clone()),
            ModelSource::Download(_) => Whisper::in_data_dir(config.data_dir.clone()),
        };
        let data_dir = config.data_dir.clone();
        let ollama_url = config.ollama_url.clone();
        let summary_model = config.summary_model.clone();
        let stream = config.recorder.clone();
        // A remote microphone has no Mac speakers to hear.
        let system_audio: Option<Box<dyn Recorder + Send + Sync>> = match &stream {
            Some(_) => None,
            None => Some(Box::new(SystemAudio::new(others_level_sink(Arc::clone(
                &events,
            ))))),
        };
        Self::with_adapters(
            config,
            move |level| Adapters {
                recorder: match stream {
                    Some(s) => {
                        s.with_level(level);
                        Box::new(s)
                    }
                    None => Box::new(CpalRecorder::new(level)),
                },
                transcriber: Box::new(transcriber),
                downloader: Box::new(HttpDownloader::default()),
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
                trash: to_trash,
                paster: Arc::new(SystemPaster),
                claude: Arc::new(SystemLauncher),
                system_audio,
            },
            events,
        )
    }

    /// [`Self::open`] over the adapters `make` builds from the level sink it
    /// is given (which reports to `events`). The threading contract is
    /// [`Self::open`]'s: never call session-locking engine methods from
    /// `events` ([`Self::model_status`] is callback-safe; presence probing may
    /// perform filesystem I/O). `config.recorder` is ignored here; supply the
    /// recorder in `make`.
    ///
    /// ```rust,no_run
    /// use std::sync::Arc;
    ///
    /// use scriber_engine::{
    ///     AFCONVERT, Adapters, Afconvert, CpalRecorder, Engine, EngineConfig, HttpDownloader,
    ///     LocalClock, Ollama, SystemLauncher, SystemPaster, Whisper, to_trash,
    /// };
    ///
    /// let engine = Engine::with_adapters(
    ///     EngineConfig::new("/path/to/data"),
    ///     |level| Adapters {
    ///         recorder: Box::new(CpalRecorder::new(level)),
    ///         transcriber: Box::new(Whisper::new("/path/to/model.bin".into())),
    ///         downloader: Box::new(HttpDownloader::default()),
    ///         clock: Box::new(LocalClock),
    ///         encoder: Box::new(Afconvert::new(AFCONVERT.into(), "/path/to/data".into())),
    ///         summarizer: Box::new(Ollama::new("http://127.0.0.1:11434", "qwen3.8:27b-mlx")),
    ///         cleaner: Box::new(Ollama::new("http://127.0.0.1:11434", "qwen3.8:27b-mlx")),
    ///         warmer: Arc::new(Ollama::new("http://127.0.0.1:11434", "qwen3.8:27b-mlx")),
    ///         trash: to_trash,
    ///         paster: Arc::new(SystemPaster),
    ///         claude: Arc::new(SystemLauncher),
    ///         // Or Some(Box::new(SystemAudio::new(others_level_sink(events)))) for meetings.
    ///         system_audio: None,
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
        let adapters = make(level_sink(Arc::clone(&events)));
        let EngineConfig {
            data_dir,
            model,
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
            paste_delay,
            claude,
        } = config;
        let can_download = matches!(model, ModelSource::Download(_));
        let (ollama_cloud_url, ollama_cloud_key) = resolve_ollama_cloud(ollama_cloud);
        let lexicon = match lexicon {
            LexiconSource::Bundled => Some(lexicon::WordList::bundled()),
            LexiconSource::File(path) => lexicon::WordList::load(&path),
            LexiconSource::None => None,
        };
        let claude = Arc::new(Claude::new(claude, Arc::clone(&adapters.claude)));
        let claude_warmer: Arc<dyn Warmer + Send + Sync> = Arc::<Claude>::clone(&claude);
        let route = Route {
            ollama: Arc::clone(&adapters.warmer),
            claude: claude_warmer,
        };
        let keep_warm = KeepWarm::start(Arc::new(route), keep_warm_every);
        let clipboard = clipboard.unwrap_or_else(|| Arc::new(NoClipboard));
        let trash = adapters.trash;
        let inner = Arc::new_cyclic(|weak| Inner {
            session: Mutex::default(),
            condvar: Condvar::new(),
            adapters,
            files: DataDir::with_trash(data_dir, trash).with_opener(editor.clone()),
            clipboard,
            events,
            queue: Jobs(Weak::clone(weak)),
            shut: AtomicBool::new(false),
            speech_jobs: AtomicUsize::new(0),
            can_download,
            library,
            library_summaries,
            editor: TextEditor::new(editor),
            ollama_url,
            ollama_cloud_url,
            ollama_cloud_key: Mutex::new(ollama_cloud_key),
            default_model: summary_model,
            keep_warm,
            claude,
            lexicon,
            paste_delay,
        });
        inner
            .adapters
            .recorder
            .on_split(split_notifier(Arc::downgrade(&inner)));
        if let Some(system) = &inner.adapters.system_audio {
            system.on_split(split_notifier(Arc::downgrade(&inner)));
        }
        let ports = inner.ports();
        // Launched with the lock held, so a job it queues cannot record its
        // outcome in the placeholder session.
        let mut guard = lock(&inner.session);
        guard.dictation = match (model_lifecycle, model) {
            (ModelLifecycle::Eager, ModelSource::Local(_)) => Dictation::launch_local(&ports),
            (ModelLifecycle::Eager, ModelSource::Download(source)) => {
                Dictation::launch_from(source, &ports)
            }
            (ModelLifecycle::Managed, ModelSource::Local(_)) => {
                Dictation::launch_managed_local(&ports)
            }
            (ModelLifecycle::Managed, ModelSource::Download(source)) => {
                Dictation::launch_managed_from(source, &ports)
            }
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

    /// Presence, residency and download capability of the selected speech
    /// model. Takes neither the session lock nor the backend context mutex, so
    /// it is safe to call from an [`Event::State`] callback (even during an
    /// active decode) and after [`Self::shutdown`]; checking file presence may
    /// perform filesystem I/O.
    #[must_use]
    pub fn model_status(&self) -> ModelStatus {
        ModelStatus {
            missing_path: self.0.adapters.transcriber.missing_model(),
            loaded: self.0.adapters.transcriber.is_loaded(),
            can_download: self.0.can_download,
        }
    }

    /// Waits while an [`Self::unload_model`] reservation is in progress unless
    /// shutdown intervenes, then refuses [`EngineError::ShutDown`] if shut
    /// down.
    fn wait_through_release<'a>(
        &self,
        mut session: MutexGuard<'a, Session>,
    ) -> Result<MutexGuard<'a, Session>, EngineError> {
        while session.releasing {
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
            Action::Record
            | Action::RecordMeeting
            | Action::Resume
            | Action::Retry
            | Action::TranscribeEntry => {
                if session.releasing {
                    return Err(EngineError::ModelBusy);
                }
            }
            Action::DownloadModel => {
                let _source = session.dictation.download_source_ready(ports)?;
                if session.releasing || session.active_loads > 0 {
                    return Err(EngineError::ModelBusy);
                }
            }
            Action::New
            | Action::Pause
            | Action::Done
            | Action::Discard
            | Action::Copy
            | Action::Accept
            | Action::UndoLearn
            | Action::DeleteEntry
            | Action::DeleteEntries
            | Action::UndoDelete
            | Action::FinishDelete
            | Action::ShowEntry
            | Action::RenameEntry
            | Action::ExportEntry
            | Action::RevealEntry
            | Action::EditEntry
            | Action::CleanEntry
            | Action::ShowChanges
            | Action::OpenVocabulary
            | Action::CloseVocabulary
            | Action::AddTerm
            | Action::RemoveTerm
            | Action::PromoteTerm
            | Action::OpenAccessibility
            | Action::WriteNotes
            | Action::CopyNotes
            | Action::OpenAudioCapture => {}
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
        self.act_from(action, text, menubar::Finish::Window)
    }

    /// The menu bar's Done: [`Self::stop`], remembered as finished from the
    /// menu bar, so the paste rule ([`menubar::should_paste`]) may paste
    /// the transcript into the app the user was using.
    ///
    /// # Errors
    ///
    /// [`Self::act`]'s, for [`Action::Done`].
    pub fn menu_done(&self) -> Result<Snapshot, EngineError> {
        self.act_from(Action::Done, "", menubar::Finish::Menu)
    }

    /// [`Self::act`], remembering `from` as where a Done or a Retry came
    /// from; a finish it causes is judged for the paste.
    fn act_from(
        &self,
        action: Action,
        text: &str,
        from: menubar::Finish,
    ) -> Result<Snapshot, EngineError> {
        let ports = self.0.ports();
        let mut session = lock(&self.0.session);
        self.refuse_if_shut()?;
        let previous = session.dictation.phase();
        if matches!(action, Action::Done | Action::Retry) {
            session.finish_from = from;
        }
        let snapshot = Self::apply_locked(&mut session, action, text, &ports)?;
        (self.0.events)(Event::State(snapshot.clone()));
        let cleanup = session.dictation.cleanup_outcome();
        paste::judge(&self.0, session.finish_from, previous, &snapshot, cleanup);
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
                    if action == Action::Done {
                        session.finish_from = menubar::Finish::Shortcut;
                    }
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
            let cleanup = session.dictation.cleanup_outcome();
            paste::judge(&self.0, session.finish_from, phase, snapshot, cleanup);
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

    /// Replaces priority-ordered embedder terms; legal in every phase, even after shutdown.
    /// Changes no revision, emits no event and writes no files or logs.
    pub fn set_terms(&self, terms: Vec<AppTerm>) {
        lock(&self.0.session).dictation.set_terms(terms);
    }

    /// Forgets embedder terms without changing session state.
    pub fn clear_terms(&self) {
        lock(&self.0.session).dictation.clear_terms();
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
    /// whisper.cpp's Metal device is a C++ static freed at exit, and it
    /// aborts the process (`GGML_ASSERT([rsets->data count] == 0)`) while a
    /// whisper context is still alive. Dropping every `Engine` handle is NOT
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
    /// most [`RELEASE_TIMEOUT`], 2 s) and kills the Claude cleanup session.
    #[must_use]
    pub fn shutdown(&self) -> ShutdownReport {
        let ports = self.0.ports();
        let mut session = lock(&self.0.session);
        let first = !self.0.shut.swap(true, Ordering::SeqCst);
        let paused_recording = first && session.dictation.apply(Action::Pause, "", &ports).is_ok();
        self.0.condvar.notify_all();
        drop(session);
        let freed_model = self.0.adapters.transcriber.unload();
        if first {
            self.0.keep_warm.shutdown();
            self.0.claude.stop();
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
        self.library_search("")
    }

    /// The library entries whose summary or transcript contains `query`
    /// ([`library::search`]: any case, whitespace runs as one space), newest
    /// first; all of them when `query` is blank, none when the library is
    /// off. It does not wait for the session.
    #[must_use]
    pub fn library_search(&self, query: &str) -> Vec<LibraryEntry> {
        if self.0.library {
            library::search(&self.0.files, query)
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
        if !self.0.library {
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

    /// Moves library entry `id`'s folder to the user's Trash and delivers an
    /// [`Event::State`] whose `library_revision` has grown, so a window lists
    /// the library again. Legal in every phase; the session is untouched. A
    /// summary or encoding still queued for the entry then finds nothing.
    /// It is [`Self::act`] with [`Action::DeleteEntry`] and the id as text.
    ///
    /// # Errors
    ///
    /// [`EngineError::NotInLibrary`]: the id names no entry the library
    /// lists, or the library is off. [`EngineError::Refused`] with
    /// [`DictationError::Trash`]: the folder could not be moved.
    /// [`EngineError::ShutDown`]: the engine has shut down.
    pub fn library_delete(&self, id: &str) -> Result<(), EngineError> {
        self.library_act(Action::DeleteEntry, id)
    }

    /// Names library entry `id` `name` (on one line): it replaces the entry's
    /// summary for good, so a model summary that lands later is dropped, and
    /// an [`Event::State`] whose `library_revision` has grown is delivered.
    /// Legal in every phase. It is [`Self::act`] with [`Action::RenameEntry`]
    /// and a [`EntryRename`] as JSON.
    ///
    /// # Errors
    ///
    /// [`EngineError::NotInLibrary`]: the id names no entry the library
    /// lists, or the library is off. [`EngineError::Refused`] with
    /// [`DictationError::EmptyName`] (a blank name) or
    /// [`DictationError::Rename`] (entry.json could not be rewritten).
    /// [`EngineError::ShutDown`]: the engine has shut down.
    pub fn library_rename(&self, id: &str, name: &str) -> Result<(), EngineError> {
        let text = serde_json::json!({ "id": id, "name": name }).to_string();
        self.library_act(Action::RenameEntry, &text)
    }

    /// Writes library entry `id` as Markdown (its name as a `#` heading, then
    /// its transcript) to `path`, an absolute path ending in `.md`, replacing
    /// any file there. Legal in every phase; the library is untouched. It is
    /// [`Self::act`] with [`Action::ExportEntry`] and a
    /// [`EntryExport`] as JSON.
    ///
    /// # Errors
    ///
    /// [`EngineError::NotInLibrary`]: as for [`Self::library_rename`].
    /// [`EngineError::Refused`] with [`DictationError::ExportPath`] (not an
    /// absolute `.md` path) or [`DictationError::Export`] (the file could
    /// not be written). [`EngineError::ShutDown`]: the engine has shut down.
    pub fn library_export(&self, id: &str, path: &str) -> Result<(), EngineError> {
        let text = serde_json::json!({ "id": id, "path": path }).to_string();
        self.library_act(Action::ExportEntry, &text)
    }

    /// Shows library entry `id`'s folder selected in the Finder, through
    /// [`EngineConfig::editor`] (`open -R`). Legal in every phase. It is
    /// [`Self::act`] with [`Action::RevealEntry`] and the id as text.
    ///
    /// # Errors
    ///
    /// [`EngineError::NotInLibrary`]: as for [`Self::library_rename`].
    /// [`EngineError::Refused`] with [`DictationError::Reveal`]: the Finder
    /// could not show it. [`EngineError::ShutDown`]: the engine has shut
    /// down.
    pub fn library_reveal(&self, id: &str) -> Result<(), EngineError> {
        self.library_act(Action::RevealEntry, id)
    }

    /// [`Self::act`] for a library action, answering nothing on success and
    /// [`EngineError::NotInLibrary`] for the core's refusal of an entry it
    /// does not list.
    fn library_act(&self, action: Action, text: &str) -> Result<(), EngineError> {
        match self.act(action, text) {
            Ok(_snapshot) => Ok(()),
            Err(EngineError::Refused(DictationError::NotInLibrary)) => {
                Err(EngineError::NotInLibrary)
            }
            Err(e) => Err(e),
        }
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
    /// glossary, the learned list and the model folder always absolute paths,
    /// both models always named ([`EngineConfig::summary_model`] where
    /// none is saved), and `paste_permission` as [`Paster::allowed`] finds it
    /// now.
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
        s.paste_permission = self.0.adapters.paster.allowed();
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
    /// device. Turning `paste_into_app` on while macOS does not let Scriber
    /// paste asks for the permission ([`Paster::request`]); `paste_permission`
    /// is never saved, and answered as [`Paster::allowed`] finds it.
    ///
    /// # Errors
    ///
    /// [`EngineError::Settings`]: the file cannot be written;
    /// [`EngineError::ShutDown`]: the engine has shut down.
    pub fn set_settings(&self, mut s: Settings) -> Result<Settings, EngineError> {
        if self.0.shut.load(Ordering::SeqCst) {
            return Err(EngineError::ShutDown);
        }
        let requested = s.model_folder.clone();
        if s.vocabulary.is_empty() {
            s.vocabulary = settings::load(&self.0.files).vocabulary;
        } else if s.vocabulary == self.default_vocabulary() {
            s.vocabulary = String::new();
        }
        if s.learned_vocabulary.is_empty() {
            s.learned_vocabulary = settings::load(&self.0.files).learned_vocabulary;
        } else if s.learned_vocabulary == self.default_learned_vocabulary() {
            s.learned_vocabulary = String::new();
        }
        if s.model_folder.is_empty() {
            s.model_folder = settings::load(&self.0.files).model_folder;
        } else if s.model_folder == self.default_model_folder() {
            s.model_folder = String::new();
        }
        let saved = settings::load(&self.0.files);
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
        settings::save(&self.0.files, &s).map_err(|e| EngineError::Settings(e.to_string()))?;
        // Turning the paste on asks macOS once, which also lists Scriber in the Accessibility pane.
        if s.paste_into_app && !saved.paste_into_app && !self.0.adapters.paster.allowed() {
            let _granted = self.0.adapters.paster.request();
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
        self.0.keep_warm.refresh(|| self.settings());
        if s.cleanup_backend != CleanupBackend::Claude {
            self.0.claude.stop();
        }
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
        InputDevices, LevelSink, LexiconSource, LocalTime, ModelSource, Phrase, PortError,
        Recorder, Summarizer, Transcriber, Warmer, fail,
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
            _prompt: Option<&str>,
        ) -> Result<Vec<Phrase>, PortError> {
            Ok(Vec::new())
        }

        fn transcribe_loaded(
            &self,
            _samples: &[f32],
            _prompt: Option<&str>,
        ) -> Result<Vec<Phrase>, PortError> {
            Ok(Vec::new())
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

        fn to_wav(&self, _m4a: &str, _wav: &str) -> Result<(), PortError> {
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

        fn notes(&self, _model: &str, _system: &str, _text: &str) -> Result<String, PortError> {
            Ok("stub-notes".to_string())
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

    #[expect(clippy::unnecessary_wraps, reason = "a TrashFolder answers a Result")]
    fn stub_trash(_folder: &std::path::Path) -> Result<(), PortError> {
        Ok(())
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
            trash: stub_trash,
            paster: Arc::new(super::NoPaster),
            claude: Arc::new(super::NoLauncher),
            system_audio: None,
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
        assert!(!stub.is_loaded(), "stub transcriber is_loaded");
        assert!(Transcriber::warm(stub).is_ok(), "stub transcriber warm");
        assert!(stub.transcribe(&[], None).is_ok(), "stub transcribe");
        assert!(
            stub.transcribe_loaded(&[], None).is_ok(),
            "stub transcribe_loaded"
        );
        assert!(!Transcriber::release(stub), "stub transcriber release");
        assert!(stub.open("").is_err(), "stub downloader open");
        assert!(stub.to_wav("", "").is_ok(), "stub encoder to_wav");
        assert!(Warmer::warm(stub, "").is_ok(), "stub warmer warm");
        assert!(Warmer::release(stub, "").is_ok(), "stub warmer release");
        assert!(stub_trash(std::path::Path::new("/x")).is_ok(), "stub trash");
    }

    #[test]
    fn library_summaries_controls_summarizer_presence_in_ports() {
        cover_stub_adapters(&StubAdapters);
        for library_summaries in [true, false] {
            let dir = TempDir::new().unwrap();
            let config = EngineConfig {
                model: ModelSource::Local(dir.path().join("missing.bin")),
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
        fn missing_model(&self) -> Option<String> {
            None
        }
        fn is_loaded(&self) -> bool {
            true
        }
        fn warm(&self) -> Result<(), PortError> {
            Ok(())
        }
        fn transcribe(&self, _: &[f32], _: Option<&str>) -> Result<Vec<Phrase>, PortError> {
            Ok(Vec::new())
        }
        fn transcribe_loaded(&self, _: &[f32], _: Option<&str>) -> Result<Vec<Phrase>, PortError> {
            Ok(Vec::new())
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
            model: ModelSource::Local(dir.path().join("missing.bin")),
            model_lifecycle: super::ModelLifecycle::Managed,
            lexicon: LexiconSource::None,
            ..EngineConfig::new(dir.path())
        };
        let engine = Engine::with_adapters(config, stub_adapters, Arc::new(|_| {}));
        assert!(
            engine.act(super::Action::New, "").is_ok(),
            "action emits event"
        );

        assert!(PresentStub.is_loaded(), "helper loaded");
        assert!(PresentStub.warm().is_ok(), "helper warm");
        assert!(
            PresentStub.transcribe(&[], None).is_ok(),
            "helper transcribe"
        );
        assert!(
            PresentStub.transcribe_loaded(&[], None).is_ok(),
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
                model: ModelSource::Local(dir.path().join("missing.bin")),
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
                model: ModelSource::Local(dir.path().join("missing.bin")),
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
    fn the_stub_cleaner_writes_stub_notes() {
        assert_eq!(
            StubAdapters.notes("", "", ""),
            Ok("stub-notes".to_string()),
            "notes"
        );
    }
}
