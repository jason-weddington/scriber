//! The core's view of the outside world. Each trait is one kind of effect;
//! the engine crate (`crates/scriber-engine`) supplies the real
//! implementations (the desktop app, its clipboard) and the tests supply
//! fakes (`tests/common`). Nothing in the core touches the microphone, the
//! transcription model, the filesystem or the clipboard except through
//! these.

use std::sync::Arc;

use crate::dictation::Job;
use crate::model::InputDevices;
use crate::speech::SpeechModel;

/// A failed effect, as one readable sentence.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct PortError(pub String);

/// Any error as a [`PortError`], for an adapter's `map_err(fail)`.
pub fn fail(e: impl std::fmt::Display) -> PortError {
    PortError(e.to_string())
}

impl From<crate::sync::Closed> for PortError {
    fn from(_: crate::sync::Closed) -> Self {
        Self("the engine has shut down".to_string())
    }
}

impl From<crate::sync::NotLoaded> for PortError {
    fn from(_: crate::sync::NotLoaded) -> Self {
        Self("the speech model is not loaded".to_string())
    }
}

/// One stretch of the transcriber's reply. `start` and `end` are sample
/// offsets (16 kHz) into the exact audio the transcriber was given, with `end`
/// exclusive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Phrase {
    /// The text, exactly as the model produced it.
    pub text: String,
    /// The first sample of the stretch.
    pub start: usize,
    /// One past the last sample of the stretch.
    pub end: usize,
}

/// Speech-recognition hints captured once when a segment is queued, with each
/// field populated and truncated according to the active model's
/// [`crate::speech::HintBudgets`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TranscribeHint {
    /// Priority-ordered, case-insensitively deduplicated vocabulary terms,
    /// truncated to the active model's `vocab_max_terms` budget (empty when
    /// the active model does not accept structured vocabulary hints).
    pub terms: Vec<String>,
    /// Optional initial style-and-glossary prompt formatted within the active
    /// model's `prompt_max_chars` budget (`None` when the active model does
    /// not accept free-text initial prompts).
    pub prompt: Option<String>,
    /// Optional bounded excerpt of recent conversation turns within the active
    /// model's `context_max_chars` budget, without Whisper's style sentence
    /// (`None` when unsupported or when no non-blank turns were supplied).
    pub context: Option<String>,
}

/// A transcriber's raw output for one audio segment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Transcription {
    /// Phrases with 16 kHz sample spans into the exact audio given to the
    /// transcriber.
    Timed(Vec<Phrase>),
    /// Plain text without timestamps; never fabricated into synthetic spans.
    Untimed(String),
}

/// Sound as the input device delivered it.
#[derive(Debug, Clone, PartialEq)]
pub struct Captured {
    /// Interleaved samples, nominally between -1 and 1.
    pub samples: Vec<f32>,
    /// Channels per frame.
    pub channels: u16,
    /// Frames per second.
    pub sample_rate: u32,
}

impl Captured {
    /// `samples` interleaved over `channels` at `sample_rate` frames per
    /// second.
    #[must_use]
    pub fn new(samples: Vec<f32>, channels: u16, sample_rate: u32) -> Self {
        Self {
            samples,
            channels,
            sample_rate,
        }
    }
}

/// The microphone: the system's input devices, and capture from one of them.
/// A silence split closes a segment while capture goes on: it never stops or
/// reopens the device.
pub trait Recorder {
    /// Starts capturing a segment from the input device named `device`, or
    /// from the system's default input device when `device` is `""`,
    /// closing a segment after `split_ms` of silence (the silence split from
    /// the settings; 0 is off). Answers the name of the device actually
    /// opened.
    ///
    /// # Errors
    ///
    /// There is no such input device, or it cannot be opened.
    fn start(&self, device: &str, split_ms: u64) -> Result<String, PortError>;

    /// The input devices there are now: the system default's name and every
    /// other one's (see [`InputDevices::new`]).
    ///
    /// # Errors
    ///
    /// The devices cannot be listed.
    fn inputs(&self) -> Result<InputDevices, PortError>;

    /// Stops capturing and hands over, as one capture, everything captured
    /// since `start` and not yet handed over, closed segments included.
    ///
    /// # Errors
    ///
    /// Nothing was being captured, or the device failed while it was.
    fn stop(&self) -> Result<Captured, PortError>;

    /// Hands over the segments the capture closed at a silence since the
    /// last call, oldest first, without stopping the device; empty when not
    /// recording.
    fn take_closed(&self) -> Vec<Captured>;

    /// Keeps `notify` and calls it on the audio thread, after the tap is
    /// unlocked, whenever capture closes a segment at a silence.
    fn on_split(&self, notify: Arc<dyn Fn() + Send + Sync>);
}

/// Speech to text.
///
/// Adapters must keep model identity lookup ([`Self::active_model`]), presence
/// probing ([`Self::missing_model`]) and residency inspection
/// ([`Self::is_loaded`]) independent of the decode context mutex so callers
/// holding the session lock (including state callbacks during an active
/// decode) can inspect model identity and status without blocking on
/// transcription or model loads.
pub trait Transcriber {
    /// The speech model this transcriber targets.
    ///
    /// Adapters must answer without taking the decode context mutex.
    fn active_model(&self) -> SpeechModel;

    /// Where the model should be, when it is not installed there.
    ///
    /// Adapters must probe file presence without taking the decode context
    /// mutex (filesystem I/O is permitted).
    fn missing_model(&self) -> Option<String>;

    /// Whether the speech model context is currently resident in memory.
    ///
    /// Adapters must read residency without taking the decode context mutex
    /// (for example, from an atomic maintained alongside context installation,
    /// release and close).
    fn is_loaded(&self) -> bool;

    /// Loads the model if it is not resident yet, reusing the single loaded
    /// context across concurrent and subsequent callers. A failed load leaves
    /// the model unloaded so a later call can retry.
    ///
    /// # Errors
    ///
    /// The model cannot be loaded, or the transcriber has been terminally
    /// unloaded ([`Self::unload`]).
    fn warm(&self) -> Result<(), PortError>;

    /// The text spoken in `samples` (16 kHz mono), steered by `hint`, loading
    /// the model on demand if it is not yet resident. Timed models return
    /// [`Transcription::Timed`] phrases in order (each phrase's text is
    /// exactly what the model produced, leading spaces included); untimed
    /// models return [`Transcription::Untimed`] without fabricating timestamps.
    ///
    /// # Errors
    ///
    /// The model cannot be loaded, the transcriber has been terminally
    /// unloaded, or the transcription fails.
    fn transcribe(
        &self,
        samples: &[f32],
        hint: &TranscribeHint,
    ) -> Result<Transcription, PortError>;

    /// The text spoken in `samples` (16 kHz mono), steered by `hint`, using
    /// only an already-resident model context without lazily loading one.
    ///
    /// # Errors
    ///
    /// The model is not currently loaded ([`crate::sync::NotLoaded`]), the
    /// transcriber has been terminally unloaded ([`crate::sync::Closed`]), or
    /// the transcription fails.
    fn transcribe_loaded(
        &self,
        samples: &[f32],
        hint: &TranscribeHint,
    ) -> Result<Transcription, PortError>;

    /// Reversibly frees the resident model context after any in-flight load or
    /// transcription finishes, completing context destruction before returning.
    /// Unlike [`Self::unload`], a later [`Self::warm`] or [`Self::transcribe`]
    /// may load the model again. Returns whether a loaded model was freed
    /// (false when already unloaded or terminally closed).
    fn release(&self) -> bool;

    /// Terminally frees the loaded model, first waiting for a load,
    /// transcription or reversible release already in progress to finish
    /// (calls still waiting for the context mutex are refused, not run) and
    /// completing context destruction before returning. Afterwards
    /// [`Self::warm`], [`Self::transcribe`] and [`Self::transcribe_loaded`]
    /// fail with a [`PortError`] and never load the model again. Returns
    /// whether a loaded model was freed (a second call returns false).
    fn unload(&self) -> bool;
}

/// The app's data folder. Paths are relative to it and use `/`; a path that
/// starts with `/` is absolute and names that file wherever it is.
pub trait Files {
    /// The contents of the file at `path`.
    ///
    /// # Errors
    ///
    /// The file is missing or unreadable.
    fn read(&self, path: &str) -> Result<Vec<u8>, PortError>;

    /// Writes the file at `path`, creating its folder if needed.
    ///
    /// # Errors
    ///
    /// The file cannot be written.
    fn write(&self, path: &str, bytes: &[u8]) -> Result<(), PortError>;

    /// The names of the files in `folder`, in any order; a missing folder
    /// has none.
    ///
    /// # Errors
    ///
    /// The folder cannot be read.
    fn list(&self, folder: &str) -> Result<Vec<String>, PortError>;

    /// Deletes the file at `path`.
    ///
    /// # Errors
    ///
    /// The file cannot be deleted.
    fn remove(&self, path: &str) -> Result<(), PortError>;

    /// Adds `bytes` to the end of the file at `path`, which must exist.
    ///
    /// # Errors
    ///
    /// The file is missing or cannot be written.
    fn append(&self, path: &str, bytes: &[u8]) -> Result<(), PortError>;

    /// Renames the file at `from` to `to` in one step, replacing any file at
    /// `to`: a reader sees the old file or the new one, never part of it.
    ///
    /// # Errors
    ///
    /// The file cannot be renamed.
    fn rename(&self, from: &str, to: &str) -> Result<(), PortError>;

    /// Atomically reserves an exclusively created empty sibling partial file
    /// beside `target` (creating its parent folder if needed).
    ///
    /// Returns `Ok(Some(path))` when this caller exclusively created and now
    /// owns `path` in the same directory as `target` (so [`Self::rename`]
    /// promotes it atomically). Returns `Ok(None)` when the candidate path
    /// already exists, leaving the existing file untouched so the caller may
    /// try another reservation.
    ///
    /// Cleanup ownership: a caller that receives `Ok(Some(path))` owns only
    /// `path` and is responsible for either promoting it with [`Self::rename`]
    /// or deleting only `path` with [`Self::remove`] on failure, never
    /// modifying or deleting another writer's partial or the final target.
    ///
    /// # Errors
    ///
    /// The sibling partial could not be created for a reason other than a name
    /// collision.
    fn reserve_partial(&self, target: &str) -> Result<Option<String>, PortError>;

    /// Flushes the file or directory at `path` to durable storage.
    ///
    /// # Errors
    ///
    /// The path is missing, cannot be opened, or cannot be synced.
    fn sync(&self, path: &str) -> Result<(), PortError>;
}

/// The network, for the speech model's download.
pub trait Downloader {
    /// Requests `url`, following redirects, and answers with its body to
    /// read. A read fails when the connection drops before the body ends.
    ///
    /// # Errors
    ///
    /// The request fails or the server answers with an error status.
    fn open(&self, url: &str) -> Result<Box<dyn std::io::Read>, PortError>;
}

/// The system clipboard.
pub trait Clipboard {
    /// Replaces the clipboard's contents with `text`.
    ///
    /// # Errors
    ///
    /// The clipboard cannot be written.
    fn write(&self, text: &str) -> Result<(), PortError>;
}

/// Where jobs go to run off the caller's thread: closed segments to
/// transcribe, the model's warm-up and its download (the engine,
/// `crates/scriber-engine`, runs each on a std thread of its own through
/// [`crate::dictation::work`], which hands the result to
/// [`crate::dictation::Dictation::complete`]).
pub trait JobQueue {
    /// Queues `job`.
    ///
    /// # Errors
    ///
    /// The worker is gone.
    fn send(&self, job: Job) -> Result<(), PortError>;
}

/// A moment in the Mac's local wall-clock time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalTime {
    /// The year, e.g. 2026.
    pub year: i32,
    /// The month, 1 to 12.
    pub month: u32,
    /// The day of the month, 1 to 31.
    pub day: u32,
    /// The hour, 0 to 23.
    pub hour: u32,
    /// The minute, 0 to 59.
    pub minute: u32,
    /// The second, 0 to 59.
    pub second: u32,
}

/// The clock, for naming a library entry after its session's start.
pub trait Clock {
    /// The local wall-clock time now.
    fn now(&self) -> LocalTime;
}

/// Audio compression, for a library entry's audio.
pub trait Encoder {
    /// Encodes the WAV file at `wav` as AAC in an M4A file at `m4a`; both
    /// paths are relative to the data folder, as for [`Files`].
    ///
    /// # Errors
    ///
    /// The encoder is missing or fails.
    fn to_m4a(&self, wav: &str, m4a: &str) -> Result<(), PortError>;
}

/// A local language model, for a library entry's one-sentence summary.
pub trait Summarizer {
    /// The model's raw answer for `transcript`; cleaning it is the core's
    /// job ([`crate::library::clean_summary`]). `model` is the Ollama model
    /// to ask; `""` means the adapter's own default.
    ///
    /// # Errors
    ///
    /// The model cannot be reached or answers with an error.
    fn summarize(&self, model: &str, transcript: &str) -> Result<String, PortError>;
}

/// A local language model, for the optional cleanup pass over a finished
/// transcript ([`crate::cleanup`]).
pub trait Cleaner {
    /// The answer to the cleanup `request` under the `system` prompt, as the
    /// adapter extracts it from the model's reply: the `transcript` verbatim,
    /// the `replacements` and `learned` arrays (an absent or unusable array
    /// being empty). Judging the reply is the core's job
    /// ([`crate::cleanup::accept_reply`]). `model` is the Ollama model to ask;
    /// `""` means the adapter's own default.
    ///
    /// # Errors
    ///
    /// The model cannot be reached, answers with an error, the reply was cut
    /// off, or the reply is not in the expected shape.
    fn clean(
        &self,
        model: &str,
        system: &str,
        request: &str,
    ) -> Result<crate::cleanup::Reply, PortError>;
}

/// A word list of ordinary English words, consulted both to distinguish
/// ordinary words from the jargon of an embedder's conversation
/// ([`crate::context`]) and to prevent ordinary-word edits or proposals from
/// entering the learned vocabulary ([`crate::learn`], [`crate::cleanup`],
/// [`crate::dictation`]). The real adapter is the engine's `WordList`.
pub trait Lexicon {
    /// Whether `word` is an ordinary word of the language. `word` arrives
    /// lowercased, so a case-sensitive list is out of contract.
    fn is_word(&self, word: &str) -> bool;
}

/// The ports only the recording library needs ([`crate::library`]).
#[derive(Clone, Copy)]
pub struct Library<'a> {
    /// Names each entry after its session's start.
    pub clock: &'a dyn Clock,
    /// Compresses each entry's audio.
    pub encoder: &'a dyn Encoder,
    /// Writes each entry's summary; `None` disables library summary work while
    /// leaving archiving and encoding available.
    pub summarizer: Option<&'a dyn Summarizer>,
}

/// Every port a session action needs, borrowed for the length of one call.
#[derive(Clone, Copy)]
pub struct Ports<'a> {
    /// The microphone.
    pub recorder: &'a dyn Recorder,
    /// Consulted for whether the model is installed; transcription itself
    /// runs off the caller's thread through [`crate::dictation::Job::run`].
    pub transcriber: &'a dyn Transcriber,
    /// The data folder: the session's audio and the glossary.
    pub files: &'a dyn Files,
    /// Where the finished transcript goes.
    pub clipboard: &'a dyn Clipboard,
    /// The transcription worker's queue.
    pub queue: &'a dyn JobQueue,
    /// The network, for the model's download.
    pub downloader: &'a dyn Downloader,
    /// The recording library's ports; `None` keeps no library.
    pub library: Option<Library<'a>>,
    /// The transcript's cleanup model; `None` never cleans up.
    pub cleaner: Option<&'a dyn Cleaner>,
    /// The ordinary-word dictionary consulted by context jargon extraction
    /// ([`crate::context`]) and vocabulary learning ([`crate::learn`],
    /// [`crate::cleanup`]); `None` disables those dictionary checks.
    pub lexicon: Option<&'a dyn Lexicon>,
}

impl<'a> Ports<'a> {
    /// Gathers the ports; each parameter is a different trait, so a mix-up
    /// does not compile.
    #[must_use]
    pub fn new(
        recorder: &'a dyn Recorder,
        transcriber: &'a dyn Transcriber,
        files: &'a dyn Files,
        clipboard: &'a dyn Clipboard,
        queue: &'a dyn JobQueue,
        downloader: &'a dyn Downloader,
    ) -> Self {
        Self {
            recorder,
            transcriber,
            files,
            clipboard,
            queue,
            downloader,
            library: None,
            cleaner: None,
            lexicon: None,
        }
    }

    /// These ports, keeping finished sessions in the recording library.
    #[must_use]
    pub fn with_library(self, library: Library<'a>) -> Self {
        Self {
            library: Some(library),
            ..self
        }
    }

    /// These ports, cleaning up each transcript with `cleaner` when the
    /// setting is on.
    #[must_use]
    pub fn with_cleaner(self, cleaner: &'a dyn Cleaner) -> Self {
        Self {
            cleaner: Some(cleaner),
            ..self
        }
    }

    /// These ports, attaching `lexicon` for context jargon extraction and
    /// vocabulary learning.
    #[must_use]
    pub fn with_lexicon(self, lexicon: &'a dyn Lexicon) -> Self {
        Self {
            lexicon: Some(lexicon),
            ..self
        }
    }
}
