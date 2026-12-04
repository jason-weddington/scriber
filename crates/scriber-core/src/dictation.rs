//! The dictation session: a state machine over [`Phase`].
//!
//! ```text
//! Idle --new--> Ready --record--> Recording --pause--> Paused --resume--> Recording
//! Recording | Paused --done--> Transcribing --(all text in)--> Finished | Failed
//! Transcribing --(all text in, cleanup on)--> Transcribing --(cleanup answered)--> Finished
//! Failed --retry--> Transcribing
//! Idle | Finished | Failed --new--> Ready (an empty session)
//! anything but Idle and Transcribing --discard--> Ready (an empty session)
//! ```
//!
//! Each pause closes a segment. The caller transcribes it off its own
//! thread with [`Job::run`] and hands the [`Outcome`] back to
//! [`Dictation::complete`], so segments transcribe while the user thinks and
//! Done only waits for the last one. With the silence split on
//! ([`Settings::silence_split_ms`](crate::model::Settings)), segments also
//! close at a sustained silence while recording goes on ([`Dictation::split`]).
//! Outcomes may arrive in any order; the
//! transcript joins segments in recording order. With the cleanup setting on
//! and a cleanup model in the ports, a non-empty transcript then goes to the
//! model as one more job ([`crate::cleanup`]) and the session stays
//! transcribing until it answers; the transcript copied is the model's reply
//! when [`cleanup::accept_reply`] keeps it, and Whisper's text otherwise, which
//! then goes through [`crate::shortcuts::to_glyphs`] and the learned spellings
//! ([`learn::enforce`]). Copy, Accept and an accepted cleanup learn the user's
//! corrections and the words the speaker spelled out into the learned list
//! ([`store::learned_path`]); Undo learning forgets them. An illegal
//! action returns [`DictationError::Illegal`] and changes nothing. A saved
//! recording's transcript can be edited, cleaned up or transcribed again
//! apart from the session (`redo`).

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Mutex;

use crate::app_terms::{self, AppTerm};
use crate::audio::{decode_wav, duration_ms, encode_wav, to_mono_16k};
use crate::cleanup;
use crate::context;
use crate::download::{self, Source};
use crate::learn;
use crate::level::silence_profile;
use crate::library::{self, CleanupRecord, clean_summary, entry_path, valid_id};
use crate::meeting::{self, Track};
use crate::model::{
    Action, Changes, Download, EntryEdit, EntryExport, EntryRename, EntryStatus, Phase, Snapshot,
};
use crate::ports::{Captured, Library, PortError, Ports};
use crate::settings;
use crate::store;
use crate::sync::lock;
use crate::transcript::{is_silent, join, kept_text, trim_trailing_silence};
use crate::vocabulary::{self, VocabularyOrder};
use serde::Serialize;

mod meet;
mod redo;
mod vocab;

pub use redo::{
    CLEANED_AGAIN, CLEANING_AGAIN, CLEANUP_UNCHANGED, NO_EDIT, NO_SPEECH_AGAIN, SAVED, SESSION,
    TRANSCRIBED_AGAIN, TRANSCRIBING_AGAIN, clean_failed, cleanup_not_used, save_failed,
    transcribe_failed, with_learned,
};

/// Who owns preparing, loading and releasing the speech model.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ModelLifecycle {
    /// The session prepares the speech model automatically: downloading when
    /// missing, warming at launch and after download, and lazily loading on
    /// segment transcription if needed.
    #[default]
    Eager,
    /// The embedding application owns speech model residency: launch queues no
    /// download or warm-up, successful download stays cold, starting or
    /// retrying speech requires an already-loaded model, and segments never
    /// lazily reload a released context.
    Managed,
}

/// Why an action was refused. The session is unchanged.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DictationError {
    /// The action is not allowed in the current phase.
    #[error("Cannot {action} while {phase}.")]
    Illegal {
        /// What was asked for.
        action: Action,
        /// Where the session was.
        phase: Phase,
    },
    /// The speech model is not installed (or still downloading); the text
    /// says which.
    #[error("{0}")]
    ModelMissing(String),
    /// The speech model is installed but not currently loaded into memory
    /// (in [`ModelLifecycle::Managed`] mode).
    #[error("The speech model is not loaded.")]
    ModelNotLoaded,
    /// A model download was asked for while the model is installed or
    /// already downloading.
    #[error("The speech model is already installed or downloading.")]
    NoDownload,
    /// A model download was asked for while the model is a local file, so
    /// there is no source to download it from.
    #[error("The speech model is a local file, so there is nothing to download.")]
    LocalModel,
    /// The microphone could not start.
    #[error("Could not start recording: {0}")]
    Recorder(PortError),
    /// The last session's audio could not be deleted.
    #[error("Could not clear the last session's audio: {0}")]
    Store(PortError),
    /// The clipboard could not be written.
    #[error("Could not copy to the clipboard: {0}")]
    Clipboard(PortError),
    /// The learned list could not be restored.
    #[error("Could not undo learning: {0}")]
    Learning(PortError),
    /// The id names no entry the library lists (or the library is off).
    #[error("That recording is no longer in the library.")]
    NotInLibrary,
    /// A library entry could not be moved to the Trash.
    #[error("Could not move the recording to the Trash: {0}")]
    Trash(PortError),
    /// Some of the entries a delete named were moved to the Trash, and the
    /// rest could not be.
    #[error("Moved {moved} of {of} to the Trash: {reason}.")]
    PartlyTrashed {
        /// How many were moved (held for Undo).
        moved: usize,
        /// How many the delete named.
        of: usize,
        /// Why the first that could not be moved was not.
        reason: PortError,
    },
    /// Undo was asked for with no delete held to undo.
    #[error("There is nothing to undo.")]
    NothingToUndo,
    /// Undo would put an entry back where another folder now has its id.
    #[error("Could not undo: a recording with the id {0} is in the library again.")]
    UndoTaken(String),
    /// A held entry could not be put back into the library.
    #[error("Could not undo: {0}")]
    Undo(PortError),
    /// The action's text is not the JSON the action takes
    /// ([`crate::model::EntryRename`], [`crate::model::EntryExport`]).
    #[error("That request to {0} is not valid.")]
    BadRequest(Action),
    /// A rename to a name with nothing in it but whitespace.
    #[error("A recording needs a name.")]
    EmptyName,
    /// A library entry could not be renamed.
    #[error("Could not rename the recording: {0}")]
    Rename(PortError),
    /// An export to a path that is not absolute or does not end in `.md`.
    #[error("A recording is exported to a Markdown file (.md).")]
    ExportPath,
    /// A library entry's Markdown could not be written.
    #[error("Could not export the recording: {0}")]
    Export(PortError),
    /// A library entry's folder could not be shown in the Finder.
    #[error("Could not show the recording in the Finder: {0}")]
    Reveal(PortError),
    /// An edited transcript could not be written into its entry.
    #[error("Could not save the transcript: {0}")]
    EditSave(PortError),
    /// A redo was asked for while another one runs.
    #[error("A recording is already being redone. Try again once it is finished.")]
    EntryBusy,
    /// A redo was asked for while recording, paused or transcribing.
    #[error("Finish or discard the dictation first, then {0}.")]
    Dictating(Action),
    /// A cleanup redo was asked for with no cleanup model in the ports.
    #[error("Cleanup with local AI is not available.")]
    NoCleaner,
    /// A transcription redo was asked for an entry that keeps no audio.
    #[error("This recording keeps no audio to transcribe.")]
    NoAudio,
    /// Changes were asked for where there is no Whisper text from before
    /// the transcript changed.
    #[error("There is no text from before cleanup to compare with.")]
    NoRaw,
    /// A term edit broke a rule of [`crate::vocabulary_edit`].
    #[error("{0}")]
    Term(#[from] crate::vocabulary_edit::TermError),
    /// A word list could not be written.
    #[error("Could not save the {0}: {1}")]
    TermSave(crate::model::TermList, PortError),
    /// System Settings could not be opened at the Accessibility pane.
    #[error("Could not open System Settings: {0}")]
    OpenSettings(PortError),
    /// A meeting was asked for with no system audio in the ports.
    #[error("Meetings need the Scriber app on the Mac, which can hear other apps.")]
    NoMeetings,
    /// Notes were asked for on an entry that is not a meeting.
    #[error("Only a meeting has notes.")]
    NotAMeeting,
    /// Notes were asked for with no cleanup backend in the ports.
    #[error("{}", crate::meeting::NOTES_NEED)]
    NoNotesBackend,
    /// A meeting's notes were asked for before they were written.
    #[error("This meeting has no notes yet.")]
    NoNotes,
    /// A cleanup or transcription redo was asked for on a meeting.
    #[error(
        "A meeting keeps its transcript as it was heard: only a dictation is cleaned up or transcribed again."
    )]
    MeetingEntry,
}

/// The sentence shown when the speech model is missing and not downloading.
#[must_use]
pub fn model_missing(path: &str) -> String {
    format!("The speech model is missing from {path}.")
}

/// The sentence shown when the speech model's download failed.
#[must_use]
pub fn download_failed(reason: &str) -> String {
    format!("Could not download the speech model: {reason}.")
}

/// Why Record is refused while the model downloads.
pub const DOWNLOADING: &str = "The speech model is still downloading.";

/// The notice shown when the chosen input device `wanted` would not open, so
/// the segment records from the Mac's default device, `opened`, instead.
#[must_use]
pub fn input_fallback(wanted: &str, opened: &str) -> String {
    format!("{wanted} is not available, so this part is recording from the Mac default, {opened}.")
}

/// Shown when the transcript was copied.
pub const COPIED: &str = "Copied to the clipboard.";

/// Shown when every segment was silent.
pub const NOTHING_HEARD: &str = "No speech was heard. If you spoke, check that Scriber may use the microphone in System Settings, Privacy & Security, Microphone.";

/// Work for the worker: one segment to transcribe, made by Pause, Done or
/// Retry; the speech model's warm-up, queued at launch and after a
/// download; the model's download, queued at launch when it is missing
/// and by [`Action::DownloadModel`]; a finished transcript to clean up, when
/// the cleanup setting is on; or, with the library on, a new library entry's
/// audio to encode and its summary to write.
#[derive(Debug, Clone, PartialEq)]
pub struct Job(Work);

#[derive(Debug, Clone, PartialEq)]
enum Work {
    /// Load the model, so the first segment does not wait for it.
    Warm,
    /// Download the model.
    Download(Source),
    /// Transcribe segment `index` of session `session`.
    Segment {
        session: u64,
        index: u32,
        samples: Vec<f32>,
        prompt: Option<String>,
        loaded_only: bool,
    },
    /// Encode library entry `id`'s `name`.wav as `name`.m4a.
    Encode { id: String, name: &'static str },
    /// Summarize library entry `id`, whose transcript is `text`.
    Summary { id: String, text: String },
    /// Clean up session `session`'s transcript `text` with written glossary
    /// `terms` and the included app terms snapshotted for spoken rendering.
    Cleanup {
        session: u64,
        text: String,
        terms: Vec<String>,
        app_terms: Vec<AppTerm>,
    },
    /// Transcribe library entry `id`'s kept audio again, for redo `token`.
    EntryTranscribe {
        token: u64,
        id: String,
        prompt: Option<String>,
        loaded_only: bool,
    },
    /// Clean up a library entry's text `text` with glossary `terms` again,
    /// for redo `token`.
    EntryCleanup {
        token: u64,
        text: String,
        terms: Vec<String>,
    },
    /// Write the notes of a meeting whose transcript is `text`, for redo
    /// `token`.
    EntryNotes { token: u64, text: String },
}

/// Which job an outcome is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mark {
    Warm,
    Download,
    Segment { session: u64, index: u32 },
    Encode,
    Summary,
    Cleanup { session: u64 },
    EntryTranscribe { token: u64 },
    EntryCleanup { token: u64 },
    EntryNotes { token: u64 },
}

impl Job {
    fn segment(
        session: u64,
        index: u32,
        samples: Vec<f32>,
        prompt: Option<String>,
        loaded_only: bool,
    ) -> Self {
        Self(Work::Segment {
            session,
            index,
            samples,
            prompt,
            loaded_only,
        })
    }

    /// Whether this job uses the speech model (`Warm` or `Segment`), for
    /// tracking outstanding speech work across lifecycle operations.
    #[must_use]
    pub fn uses_speech_model(&self) -> bool {
        matches!(
            self.0,
            Work::Warm | Work::Segment { .. } | Work::EntryTranscribe { .. }
        )
    }

    fn mark(&self) -> Mark {
        match &self.0 {
            Work::Warm => Mark::Warm,
            Work::Download(_) => Mark::Download,
            Work::Segment { session, index, .. } => Mark::Segment {
                session: *session,
                index: *index,
            },
            Work::Encode { .. } => Mark::Encode,
            Work::Summary { .. } => Mark::Summary,
            Work::Cleanup { session, .. } => Mark::Cleanup { session: *session },
            Work::EntryTranscribe { token, .. } => Mark::EntryTranscribe { token: *token },
            Work::EntryCleanup { token, .. } => Mark::EntryCleanup { token: *token },
            Work::EntryNotes { token, .. } => Mark::EntryNotes { token: *token },
        }
    }

    /// Builds a failed [`Outcome`] for this job with `reason`, preserving its
    /// mark and identifiers for [`Dictation::complete`].
    #[must_use]
    pub fn failed(&self, reason: impl Into<String>) -> Outcome {
        Outcome {
            mark: self.mark(),
            result: Err(reason.into()),
        }
    }

    /// Does the work. A silent segment is not sent to the transcriber, any
    /// other segment is trimmed of trailing silence before transcription, and
    /// the hallucination length test measures the trimmed audio, because that
    /// is what Whisper heard. A final phrase that is a known hallucination
    /// over silent audio is dropped, and so is a short segment's
    /// hallucination or text with no letter or digit (see
    /// [`crate::transcript`]). A download
    /// calls `progress` with the bytes received as each whole percent
    /// arrives (see [`download::fetch`]). The warm-up's outcome changes
    /// nothing: a model that failed to load is loaded again by the first
    /// segment, which reports the failure. An encode replaces the entry's
    /// audio.wav with audio.m4a, keeping the WAV when encoding fails; a
    /// summary replaces the entry's excerpt with the model's sentence, and
    /// leaves it when the model fails or says nothing. A cleanup asks the
    /// cleanup model for its structured reply to [`cleanup::request`] under
    /// [`cleanup::PROMPT`]; judging it is left to [`Dictation::complete`].
    #[must_use]
    pub fn run(&self, ports: &Ports<'_>, progress: &dyn Fn(u64)) -> Outcome {
        let result = match &self.0 {
            Work::Warm => ports
                .transcriber
                .warm()
                .map(|()| None)
                .map_err(|e| e.to_string()),
            Work::Download(source) => {
                let result = download::fetch(source, ports.files, ports.downloader, progress);
                let configured = settings::load(ports.files).model_folder;
                let target = store::model_path(ports.files);
                let partial = format!("{target}.part");
                log_model(
                    ports,
                    &DownloadLine {
                        event: "download",
                        configured: &configured,
                        target: &target,
                        partial: &partial,
                        outcome: if result.is_ok() {
                            "downloaded"
                        } else {
                            "failed"
                        },
                        error: result.as_ref().err().cloned(),
                    },
                );
                result.map(|()| None)
            }
            Work::Segment { samples, .. } if is_silent(samples) => Ok(None),
            Work::Segment {
                samples,
                prompt,
                loaded_only,
                ..
            } => {
                let heard_audio = trim_trailing_silence(samples);
                let phrases = if *loaded_only {
                    ports
                        .transcriber
                        .transcribe_loaded(heard_audio, prompt.as_deref())
                } else {
                    ports.transcriber.transcribe(heard_audio, prompt.as_deref())
                };
                phrases
                    .map(|phrases| kept_text(heard_audio, &phrases).map(cleanup::Reply::new))
                    .map_err(|e| e.to_string())
            }
            Work::Encode { id, name } => encode(id, name, ports).map(|()| None),
            Work::Summary { id, text } => {
                summarize(id, text, ports).map(|summary| Some(cleanup::Reply::new(summary)))
            }
            Work::Cleanup {
                text,
                terms,
                app_terms,
                ..
            } => clean(text, terms, app_terms, ports),
            Work::EntryTranscribe {
                id,
                prompt,
                loaded_only,
                ..
            } => redo::heard_again(id, prompt.as_deref(), *loaded_only, ports),
            Work::EntryCleanup { text, terms, .. } => clean(text, terms, &[], ports),
            Work::EntryNotes { text, .. } => meet::notes(text, ports),
        };
        Outcome {
            mark: self.mark(),
            result,
        }
    }
}

/// Asks the cleanup model for its structured reply to `text` with glossary
/// `terms` and the app terms `app_terms`.
fn clean(
    text: &str,
    terms: &[String],
    app_terms: &[AppTerm],
    ports: &Ports<'_>,
) -> Result<Option<cleanup::Reply>, String> {
    match ports.cleaner {
        None => Err(CLEANUP_OFF.to_string()),
        Some(cleaner) => cleaner
            .clean(
                &settings::load(ports.files).cleanup_model,
                cleanup::PROMPT,
                &cleanup::request(text, terms, app_terms),
            )
            .map(Some)
            .map_err(|e| e.to_string()),
    }
}

/// Why a library job did nothing, when the library is off.
const LIBRARY_OFF: &str = "the library is off";

/// Why a summary job did nothing, when the library has no summarizer.
const SUMMARIZER_UNAVAILABLE: &str = "the library summarizer is unavailable";

/// Why a cleanup job did nothing, when there is no cleanup model.
const CLEANUP_OFF: &str = "the cleanup model is off";

/// Why a library job did nothing, for an id that is not an entry's.
const NOT_IN_LIBRARY: &str = "not in the library";

/// The library's ports, for a job on entry `id`.
fn library_for<'a>(id: &str, ports: &Ports<'a>) -> Result<Library<'a>, String> {
    let library = ports.library.ok_or(LIBRARY_OFF)?;
    if valid_id(id) {
        Ok(library)
    } else {
        Err(NOT_IN_LIBRARY.to_string())
    }
}

/// Encodes entry `id`'s `name`.wav as `name`.m4a, removing whichever of the
/// two is not kept (ignoring a failure to remove it).
fn encode(id: &str, name: &str, ports: &Ports<'_>) -> Result<(), String> {
    let library = library_for(id, ports)?;
    let wav = entry_path(id, &format!("{name}.wav"));
    let m4a = entry_path(id, &format!("{name}.m4a"));
    match library.encoder.to_m4a(&wav, &m4a) {
        Ok(()) => {
            let _removed = ports.files.remove(&wav);
            Ok(())
        }
        Err(e) => {
            let _removed = ports.files.remove(&m4a);
            Err(e.to_string())
        }
    }
}

/// Asks the model for entry `id`'s summary and writes it into the entry.
fn summarize(id: &str, text: &str, ports: &Ports<'_>) -> Result<String, String> {
    let library = library_for(id, ports)?;
    let summarizer = library.summarizer.ok_or(SUMMARIZER_UNAVAILABLE)?;
    let model = settings::load(ports.files).summary_model;
    let raw = summarizer
        .summarize(&model, text)
        .map_err(|e| e.to_string())?;
    let summary = clean_summary(&raw).ok_or("the summary was empty")?;
    library::set_summary(ports.files, id, &summary, &model).map_err(|e| e.to_string())?;
    Ok(summary)
}

/// Parses an action's JSON `text`, refusing anything else as a bad request
/// for `action`.
fn request<T: serde::de::DeserializeOwned>(
    action: Action,
    text: &str,
) -> Result<T, DictationError> {
    serde_json::from_str(text).map_err(|_| DictationError::BadRequest(action))
}

/// [`Action::ExportEntry`]: writes the entry `text` names as Markdown
/// ([`library::markdown`]) to the absolute `.md` path it names, replacing
/// any file there. The library and the session are untouched.
///
/// # Errors
///
/// [`DictationError::BadRequest`]: `text` is not an [`EntryExport`];
/// [`DictationError::ExportPath`]: the path is not absolute or does not end
/// in `.md` (any case); [`DictationError::NotInLibrary`]: the library is off
/// or lists no such entry; [`DictationError::Export`]: the file cannot be
/// written.
fn export_entry(text: &str, ports: &Ports<'_>) -> Result<(), DictationError> {
    let export: EntryExport = request(Action::ExportEntry, text)?;
    if !export.path.starts_with('/') || !export.path.to_lowercase().ends_with(".md") {
        return Err(DictationError::ExportPath);
    }
    let markdown = ports
        .library
        .and_then(|_| library::markdown(ports.files, &export.id))
        .ok_or(DictationError::NotInLibrary)?;
    ports
        .files
        .write(&export.path, markdown.as_bytes())
        .map_err(DictationError::Export)
}

/// [`Action::RevealEntry`]: shows entry `id`'s folder in the Finder.
///
/// # Errors
///
/// [`DictationError::NotInLibrary`]: the library is off or lists no such
/// entry; [`DictationError::Reveal`]: the Finder cannot show it.
fn reveal_entry(id: &str, ports: &Ports<'_>) -> Result<(), DictationError> {
    if ports.library.is_none() || !library::listed(ports.files, id) {
        return Err(DictationError::NotInLibrary);
    }
    ports
        .files
        .reveal(&library::folder(id))
        .map_err(DictationError::Reveal)
}

/// A job's result, for [`Dictation::complete`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    mark: Mark,
    result: Result<Option<cleanup::Reply>, String>,
}

/// The speech model's download.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
enum Fetch {
    /// Not running: the model is installed, or nothing has started it.
    #[default]
    Idle,
    /// Running, with this many bytes received.
    Running(u64),
    /// Failed, for this reason.
    Failed(String),
}

/// Runs `job` on a worker thread for the session in `shared`, reporting
/// each snapshot it changes through `report`: a download's progress as it
/// goes, then the outcome. The lock is held only to record them, never
/// while the job works.
pub fn work(shared: &Mutex<Dictation>, job: &Job, ports: &Ports<'_>, report: &dyn Fn(Snapshot)) {
    let progress = |bytes| report(lock(shared).progress(bytes, ports));
    let outcome = job.run(ports, &progress);
    report(lock(shared).complete(outcome, ports));
}

/// The session's start kept in [`store::STARTED`], if it is a title.
fn started(ports: &Ports<'_>) -> Option<String> {
    let bytes = ports.files.read(store::STARTED).ok()?;
    let text = String::from_utf8(bytes).ok()?;
    let text = text.trim();
    let shape = "DDDD-DD-DD DD:DD:DD";
    let fits = text.chars().count() == shape.len()
        && text.chars().zip(shape.chars()).all(|(c, s)| match s {
            'D' => c.is_ascii_digit(),
            other => c == other,
        });
    fits.then(|| text.to_string())
}

/// A [`store::MICROPHONE_LOG`] line for one Record or Resume.
#[derive(Serialize)]
struct StartLine<'a> {
    event: &'static str,
    started: Option<&'a str>,
    action: &'static str,
    wanted: &'a str,
    opened: Option<&'a str>,
    outcome: &'static str,
    first_error: Option<String>,
    second_error: Option<String>,
    mismatch: bool,
    split_ms: u64,
}

/// A [`store::MICROPHONE_LOG`] line for one closed segment.
#[derive(Serialize)]
struct SegmentLine<'a> {
    event: &'static str,
    started: Option<&'a str>,
    device: Option<&'a str>,
    channels: u16,
    sample_rate: u32,
    samples: usize,
    peak: f32,
    cause: &'static str,
    longest_silence_ms: u64,
    quietest_rms: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    track: Option<&'static str>,
}

/// A [`store::LEARNING_LOG`] line for one Copy that found corrections.
#[derive(Serialize)]
struct LearnLine<'a> {
    event: &'static str,
    started: Option<&'a str>,
    path: &'a str,
    found: &'a [String],
    added: &'a [String],
    outcome: &'static str,
    error: Option<String>,
}

/// A [`store::LEARNING_LOG`] line for one Undo of learning.
#[derive(Serialize)]
struct UndoLine<'a> {
    event: &'static str,
    started: Option<&'a str>,
    path: &'a str,
    removed: &'a [String],
    outcome: &'static str,
    error: Option<String>,
}

/// Writes `line` to [`store::LEARNING_LOG`], best effort.
fn log_learning(ports: &Ports<'_>, line: &impl Serialize) {
    if let Ok(text) = serde_json::to_string(line) {
        store::log_learning(ports.files, &text);
    }
}

/// A [`store::MODEL_LOG`] line for one launch's model decision.
#[derive(Serialize)]
struct LaunchLine<'a> {
    event: &'static str,
    configured: &'a str,
    target: &'a str,
    partial: &'a str,
    outcome: &'static str,
}

/// A [`store::MODEL_LOG`] line for one download's outcome.
#[derive(Serialize)]
struct DownloadLine<'a> {
    event: &'static str,
    configured: &'a str,
    target: &'a str,
    partial: &'a str,
    outcome: &'static str,
    error: Option<String>,
}

/// Writes `line` to [`store::MODEL_LOG`], best effort.
fn log_model(ports: &Ports<'_>, line: &impl Serialize) {
    if let Ok(text) = serde_json::to_string(line) {
        store::log_model(ports.files, &text);
    }
}

/// Learns `found` (the terms an edit or a cleanup qualified for) under
/// `terms` (the spellings to save) into the learned list
/// ([`store::learned_path`]) and logs it with `started`. Nothing happens when
/// there is no correction. Answers the terms placed at the list's head and
/// the list as it was before, when it was saved.
fn remember_terms(
    found: &[String],
    terms: &[String],
    started: Option<&str>,
    ports: &Ports<'_>,
) -> Option<(Vec<String>, Vec<String>)> {
    if found.is_empty() {
        return None;
    }
    let mut saved = None;
    let mut error = None;
    let outcome = if found.len() > learn::MAX_RUNS {
        "capped"
    } else if let Some(list) = store::learned(ports.files) {
        let (new, placed) = learn::remember(&list, terms, &vocabulary_terms(ports));
        if placed.is_empty() {
            "nothing_added"
        } else if let Err(e) = store::save_learned(ports.files, &new) {
            error = Some(e.to_string());
            "write_failed"
        } else {
            saved = Some((placed, list));
            "saved"
        }
    } else {
        "unreadable"
    };
    let path = store::learned_path(ports.files);
    log_learning(
        ports,
        &LearnLine {
            event: "learn",
            started,
            path: &path,
            found,
            added: saved.as_ref().map_or(&[], |(placed, _)| placed.as_slice()),
            outcome,
            error,
        },
    );
    saved
}

/// The glossary's terms ordered by `order` ([`vocabulary::glossary_ordered`]).
fn glossary(order: VocabularyOrder, ports: &Ports<'_>) -> Vec<String> {
    let learned = store::learned(ports.files).unwrap_or_default();
    vocabulary::glossary_ordered(order, &learned, &vocabulary_terms(ports))
}

/// The terms of the user's glossary file.
fn vocabulary_terms(ports: &Ports<'_>) -> Vec<String> {
    vocabulary::terms(&store::vocabulary(ports.files).unwrap_or_default())
}

/// Appends the context terms of `turns` to `terms` — skipping any the user's
/// terms already hold, ignoring case — and answers the ones appended, in the
/// order [`context::terms`] put them.
fn append_context(turns: &[String], ports: &Ports<'_>, terms: &mut Vec<String>) -> Vec<String> {
    let lexicon = ports.lexicon;
    let ask = |word: &str| lexicon.is_some_and(|lexicon| lexicon.is_word(word));
    let is_word: Option<&dyn Fn(&str) -> bool> = if lexicon.is_some() { Some(&ask) } else { None };
    let mut appended = Vec::new();
    for term in context::terms(turns, is_word, context::MAX_TERMS) {
        let lowered = term.to_lowercase();
        if !terms.iter().any(|t| t.to_lowercase() == lowered) {
            terms.push(term.clone());
            appended.push(term);
        }
    }
    appended
}

/// Writes `line` to [`store::MICROPHONE_LOG`], best effort.
fn log(ports: &Ports<'_>, line: &impl Serialize) {
    if let Ok(text) = serde_json::to_string(line) {
        store::log_microphone(ports.files, &text);
    }
}

/// A segment's state.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Slot {
    /// Being transcribed.
    Pending,
    /// Transcribed: the kept text, or `None` for silence.
    Heard(Option<String>),
    /// Not transcribed, for this reason.
    Failed(String),
}

/// One dictation session and the app's place in it. The default is idle,
/// with no session and no download source: until [`Self::launch`] or
/// [`Self::launch_from`] sets one, [`Action::DownloadModel`] is refused with
/// [`DictationError::LocalModel`].
#[derive(Debug, Default)]
pub struct Dictation {
    phase: Phase,
    /// Bumped by every New and Discard, so a late outcome from a session
    /// that is gone is ignored.
    session: u64,
    slots: BTreeMap<u32, Slot>,
    next_index: u32,
    /// The length of the audio of every closed segment.
    recorded_ms: u64,
    prompt: Option<String>,
    prompt_user_terms: Vec<String>,
    prompt_app_terms: Vec<String>,
    app_terms: Vec<AppTerm>,
    text: String,
    /// Whisper's joined transcript of the finished session, before cleanup, the shortcut glyphs and the learned spellings.
    raw: Option<String>,
    error: Option<String>,
    notice: Option<String>,
    /// Bumped by every applied action and every accepted result.
    revision: u64,
    /// The speech model's download.
    fetch: Fetch,
    /// The session's start, as a library title, once it has recorded with
    /// the library on.
    started: Option<String>,
    /// Bumped by every entry added to the library and every summary written.
    library_revision: u64,
    /// What the download fetches: the model, except in tests; `None` when
    /// the model is a local file ([`Self::launch_local`]).
    source: Option<Source>,
    /// Who owns preparing, loading and releasing the speech model.
    lifecycle: ModelLifecycle,
    /// How `vocabulary.txt` and `learned.txt` are ordered in Whisper's prompt
    /// and AI cleanup's glossary.
    vocabulary_order: VocabularyOrder,
    /// While the cleanup model works on the transcript: Whisper's
    /// transcript and the glossary terms sent with it.
    cleaning: Option<(String, Vec<String>, Vec<AppTerm>)>,
    /// The input device opened for the session's latest segment.
    microphone: Option<String>,
    /// The terms the last learning Copy added to the learned list
    /// ([`store::learned_path`]).
    learned: Vec<String>,
    /// The learned list ([`store::learned_path`]) as it was before the last
    /// learning write, for Undo.
    undo: Option<Vec<String>>,
    /// The embedder's conversation turns, newest last. Only
    /// [`Self::set_context`] and [`Self::clear_context`] change them: New,
    /// Discard and recovery leave them alone.
    context: Vec<String>,
    /// The turns and context terms of the recording being filed, as they
    /// stood when its cleanup job was built, for `context.json`.
    recorded_context: Option<library::RecordedContext>,
    /// The ids the last delete moved into [`library::HOLDING`], for Undo,
    /// until they go on to the Trash.
    held: Vec<String>,
    /// The library entry the window shows ([`Action::ShowEntry`]), which
    /// the automatic clearing never moves.
    shown: Option<String>,
    /// The redo running on a library entry, if any: only one at a time.
    redo: Option<redo::Redo>,
    /// Counts the redos started, so an outcome is matched to its own.
    redos: u64,
    /// What the last edit or redo of an entry did or is doing.
    entry_status: Option<EntryStatus>,
    /// The changes [`Action::ShowChanges`] asked for, kept up to date.
    changes: Option<Changes>,
    /// The vocabulary editor's lists while it is open.
    vocabulary_view: Option<crate::model::VocabularyView>,
    /// The cleanup pass's label for the last finish (`""` before one), which
    /// [`crate::menubar::should_paste`] reads through [`Dictation::cleanup_outcome`].
    cleanup_outcome: &'static str,
    /// Whether the session is a meeting ([`Action::RecordMeeting`]).
    meeting: bool,
    /// A meeting's segments: each one's track and where it starts in it.
    tracks: BTreeMap<u32, (Track, u64)>,
    /// The length of the system audio of every closed segment of a meeting
    /// (`recorded_ms` counts the microphone's).
    others_ms: u64,
    /// Whether the system audio is capturing now.
    others_on: bool,
    /// Whether any system-audio segment of a meeting held a sample that was
    /// not exactly zero (a denied permission delivers only zeros); true
    /// after a relaunch, which cannot tell.
    others_heard: bool,
    /// Why the system audio is not being captured, in a meeting.
    others_error: Option<String>,
    /// The library entry the finished session was kept as.
    archived: Option<String>,
}

impl Dictation {
    /// Runs one action from the window and answers with the new snapshot.
    /// `text` is the edited transcript for [`Action::Copy`] and [`Action::Accept`], the
    /// entry's id for [`Action::DeleteEntry`], [`Action::RevealEntry`],
    /// [`Action::ShowEntry`], [`Action::CleanEntry`] and
    /// [`Action::TranscribeEntry`], a JSON array of ids for
    /// [`Action::DeleteEntries`], an [`EntryRename`], [`EntryExport`] or
    /// [`EntryEdit`] as JSON for [`Action::RenameEntry`],
    /// [`Action::ExportEntry`] and [`Action::EditEntry`], an id, [`SESSION`]
    /// or `""` for [`Action::ShowChanges`], a [`crate::model::TermAdd`] or
    /// [`crate::model::TermRemove`] as JSON for [`Action::AddTerm`] and
    /// [`Action::RemoveTerm`], the learned term for [`Action::PromoteTerm`],
    /// and ignored otherwise. Segments
    /// the action closes go to the queue; one the queue refuses fails at
    /// once, so it can be retried. The changes shown ([`Action::ShowChanges`])
    /// are computed again after every applied action, and so are the
    /// vocabulary editor's lists while it is open.
    ///
    /// # Errors
    ///
    /// The action's own errors; see each method.
    pub fn apply(
        &mut self,
        action: Action,
        text: &str,
        ports: &Ports<'_>,
    ) -> Result<Snapshot, DictationError> {
        let jobs = match action {
            Action::New => self.new_session(ports).map(|()| Vec::new()),
            Action::Record => self.record(ports).map(|()| Vec::new()),
            Action::Pause => self.pause(ports).map(Vec::from_iter),
            Action::Resume => self.resume(ports).map(|()| Vec::new()),
            Action::Done => self.done(ports).map(Vec::from_iter),
            Action::Discard => self.discard(ports).map(|()| Vec::new()),
            Action::Retry => self.retry(ports),
            Action::Copy => self.copy(text, ports).map(|()| Vec::new()),
            Action::Accept => self.accept(text, ports).map(|()| Vec::new()),
            Action::DownloadModel => self.download_model(ports).map(|job| vec![job]),
            Action::UndoLearn => self.undo_learn(ports).map(|()| Vec::new()),
            Action::DeleteEntry => self.delete_entry(text, ports).map(|()| Vec::new()),
            Action::DeleteEntries => request::<Vec<String>>(Action::DeleteEntries, text)
                .and_then(|ids| self.delete_entries(&ids, ports))
                .map(|()| Vec::new()),
            Action::UndoDelete => self.undo_delete(ports).map(|()| Vec::new()),
            Action::FinishDelete => self.finish_delete(ports).map(|()| Vec::new()),
            Action::ShowEntry => {
                self.shown = (!text.is_empty()).then(|| text.to_string());
                Ok(Vec::new())
            }
            Action::RenameEntry => self.rename_entry(text, ports).map(|()| Vec::new()),
            Action::ExportEntry => export_entry(text, ports).map(|()| Vec::new()),
            Action::RevealEntry => reveal_entry(text, ports).map(|()| Vec::new()),
            Action::EditEntry => request::<EntryEdit>(Action::EditEntry, text)
                .and_then(|edit| self.edit_entry(&edit, ports))
                .map(|()| Vec::new()),
            Action::CleanEntry => self.clean_entry(text, ports).map(|job| vec![job]),
            Action::TranscribeEntry => self.transcribe_entry(text, ports).map(|job| vec![job]),
            Action::ShowChanges => self.show_changes(text, ports).map(|()| Vec::new()),
            Action::OpenVocabulary | Action::CloseVocabulary => {
                self.show_vocabulary(action == Action::OpenVocabulary);
                Ok(Vec::new())
            }
            Action::AddTerm => request::<crate::model::TermAdd>(Action::AddTerm, text)
                .and_then(|add| self.add_term(&add, ports))
                .map(|()| Vec::new()),
            Action::RemoveTerm => request::<crate::model::TermRemove>(Action::RemoveTerm, text)
                .and_then(|remove| self.remove_term(&remove, ports))
                .map(|()| Vec::new()),
            Action::PromoteTerm => self.promote_term(text, ports).map(|()| Vec::new()),
            Action::OpenAccessibility => ports
                .files
                .open_url(crate::menubar::ACCESSIBILITY_PANE)
                .map_err(DictationError::OpenSettings)
                .map(|()| Vec::new()),
            Action::RecordMeeting => self.record_meeting(ports).map(|()| Vec::new()),
            Action::WriteNotes => self.write_notes(text, ports).map(|job| vec![job]),
            Action::CopyNotes => meet::copy_notes(text, ports).map(|()| Vec::new()),
            Action::OpenAudioCapture => ports
                .files
                .open_url(meeting::AUDIO_CAPTURE_PANE)
                .map_err(DictationError::OpenSettings)
                .map(|()| Vec::new()),
        }?;
        self.revision = self.revision.wrapping_add(1);
        self.queue(jobs, ports);
        self.refresh_changes(ports);
        self.refresh_vocabulary(ports);
        Ok(self.snapshot(ports))
    }

    /// Sends each job to the worker; one the queue refuses fails at once.
    fn queue(&mut self, jobs: Vec<Job>, ports: &Ports<'_>) {
        for job in jobs {
            let mark = job.mark();
            if let Err(e) = ports.queue.send(job) {
                let result = Err(format!("it could not be queued: {e}"));
                self.record_outcome(Outcome { mark, result }, ports);
            }
        }
    }

    /// The state at launch ([`Self::recover`]). When the speech model is
    /// installed its warm-up is queued, so the first segment does not wait
    /// seconds for it to load (a queue that refuses it only means the first
    /// segment loads the model itself); when it is missing its download is.
    #[must_use]
    pub fn launch(ports: &Ports<'_>) -> Self {
        Self::launch_from(Source::default(), ports)
    }

    /// [`Self::launch`], downloading the model from `source`.
    #[must_use]
    pub fn launch_from(source: Source, ports: &Ports<'_>) -> Self {
        let mut this = Self {
            source: Some(source.clone()),
            ..Self::recover(ports)
        };
        let job = if ports.transcriber.missing_model().is_some() {
            this.fetch = Fetch::Running(0);
            let configured = settings::load(ports.files).model_folder;
            let target = store::model_path(ports.files);
            let partial = format!("{target}.part");
            log_model(
                ports,
                &LaunchLine {
                    event: "launch",
                    configured: &configured,
                    target: &target,
                    partial: &partial,
                    outcome: "download",
                },
            );
            Job(Work::Download(source))
        } else {
            let configured = settings::load(ports.files).model_folder;
            let target = store::model_path(ports.files);
            let partial = format!("{target}.part");
            log_model(
                ports,
                &LaunchLine {
                    event: "launch",
                    configured: &configured,
                    target: &target,
                    partial: &partial,
                    outcome: "already_installed",
                },
            );
            Job(Work::Warm)
        };
        this.queue(vec![job], ports);
        this
    }

    /// [`Self::launch`] for a model that is a local file, with no download
    /// source: the warm-up is queued when the model is installed, and
    /// nothing when it is missing (the snapshot says where it belongs, and
    /// [`Action::DownloadModel`] is refused with [`DictationError::LocalModel`]).
    #[must_use]
    pub fn launch_local(ports: &Ports<'_>) -> Self {
        let mut this = Self::recover(ports);
        if ports.transcriber.missing_model().is_none() {
            this.queue(vec![Job(Work::Warm)], ports);
        }
        this
    }

    /// Managed-lifecycle launch with a download `source`: recovers once from
    /// disk and retains `source` for explicit [`Action::DownloadModel`],
    /// queuing neither a download nor a warm-up.
    #[must_use]
    pub fn launch_managed_from(source: Source, ports: &Ports<'_>) -> Self {
        Self {
            source: Some(source),
            lifecycle: ModelLifecycle::Managed,
            ..Self::recover(ports)
        }
    }

    /// Managed-lifecycle launch for a local model file with no download
    /// source: recovers once from disk and queues no warm-up.
    #[must_use]
    pub fn launch_managed_local(ports: &Ports<'_>) -> Self {
        Self {
            lifecycle: ModelLifecycle::Managed,
            ..Self::recover(ports)
        }
    }

    /// The speech model lifecycle mode of this session.
    #[must_use]
    pub fn lifecycle(&self) -> ModelLifecycle {
        self.lifecycle
    }

    /// Where the session is, without building a snapshot.
    #[must_use]
    pub fn phase(&self) -> Phase {
        self.phase
    }

    /// The cleanup pass's label for the last finish: one of
    /// [`cleanup::OFF`], [`cleanup::UNCHANGED`], [`cleanup::CLEANED`],
    /// [`cleanup::FAILED`] or a rejection's label; `""` before the first.
    #[must_use]
    pub fn cleanup_outcome(&self) -> &'static str {
        self.cleanup_outcome
    }

    /// Configures how `vocabulary.txt` and `learned.txt` are ordered in
    /// Whisper's prompt and AI cleanup's glossary. If a recovered failed
    /// session already built its prompt, it is rebuilt under `order`.
    #[must_use]
    pub fn with_vocabulary_order(mut self, order: VocabularyOrder, ports: &Ports<'_>) -> Self {
        self.vocabulary_order = order;
        if self.prompt.is_some() {
            self.prompt_user_terms = glossary(self.vocabulary_order, ports);
            self.prompt = Some(vocabulary::prompt_with_app_ordered(
                self.vocabulary_order,
                &self.app_terms,
                &self.prompt_user_terms,
            ));
        }
        self
    }

    /// Whether the session currently owns or expects speech-model activity
    /// (recording, paused, transcribing or downloading the model).
    #[must_use]
    pub fn speech_model_busy(&self) -> bool {
        matches!(
            self.phase,
            Phase::Recording | Phase::Paused | Phase::Transcribing
        ) || matches!(self.fetch, Fetch::Running(_))
    }

    /// Checks whether the speech model file is installed and not currently
    /// downloading.
    ///
    /// A running fetch is refused even if the destination file is already
    /// visible on disk.
    ///
    /// # Errors
    ///
    /// [`DictationError::ModelMissing`] with [`DOWNLOADING`] while a fetch is
    /// running, [`download_failed`] after a failed fetch while the file is
    /// missing, or [`model_missing`] otherwise.
    pub fn ensure_model_installed(&self, ports: &Ports<'_>) -> Result<(), DictationError> {
        let failed = match &self.fetch {
            Fetch::Running(_) => {
                return Err(DictationError::ModelMissing(DOWNLOADING.to_string()));
            }
            Fetch::Failed(reason) => Some(reason.as_str()),
            Fetch::Idle => None,
        };
        if let Some(path) = ports.transcriber.missing_model() {
            let why = match failed {
                Some(reason) => download_failed(reason),
                None => model_missing(&path),
            };
            return Err(DictationError::ModelMissing(why));
        }
        Ok(())
    }

    /// Checks whether the speech model is ready for managed speech admission:
    /// no running fetch, file installed on disk, and model context resident
    /// in memory.
    ///
    /// # Errors
    ///
    /// [`DictationError::ModelMissing`] or [`DictationError::ModelNotLoaded`].
    pub fn ensure_managed_speech_ready(&self, ports: &Ports<'_>) -> Result<(), DictationError> {
        self.ensure_model_installed(ports)?;
        if !ports.transcriber.is_loaded() {
            return Err(DictationError::ModelNotLoaded);
        }
        Ok(())
    }

    /// The state found on disk: finished with the last session's kept
    /// transcript; failed with the segments of a session that never finished
    /// (a crash, a quit mid-transcription) waiting for Retry; or idle. It
    /// has no download source, so [`Action::DownloadModel`] is refused with
    /// [`DictationError::LocalModel`].
    #[must_use]
    pub fn recover(ports: &Ports<'_>) -> Self {
        let mut this = Self {
            started: started(ports),
            ..Self::default()
        };
        let mut stored = store::stored(ports.files).unwrap_or_default();
        if ports.files.read(store::MEETING).is_ok() {
            this.meeting = true;
            this.others_heard = true;
            this.tracks = meet::stored_tracks(ports);
            stored = this.tracks.keys().copied().collect();
        }
        if let Some(text) = store::transcript(ports.files) {
            this.slots = stored.iter().map(|i| (*i, Slot::Heard(None))).collect();
            this.text = text;
            this.phase = Phase::Finished;
        } else if !stored.is_empty() {
            this.slots = stored
                .iter()
                .map(|i| (*i, Slot::Failed("interrupted".to_string())))
                .collect();
            this.prompt_user_terms = glossary(this.vocabulary_order, ports);
            this.prompt = Some(vocabulary::prompt_with_app_ordered(
                this.vocabulary_order,
                &[],
                &this.prompt_user_terms,
            ));
            this.phase = Phase::Failed;
            this.error = Some(format!(
                "The last session was not transcribed. Retry to transcribe its {} recorded {}, or start a new session.",
                stored.len(),
                if stored.len() == 1 { "part" } else { "parts" }
            ));
        }
        if let Some(lib) = ports.library {
            // A delete whose Undo the last run never finished: on to the
            // Trash now (a folder that will not go stays held for next time).
            for id in library::held(ports.files) {
                let _later = ports.files.trash(&library::held_folder(&id));
            }
            let _cleared = this.clear_old(lib, ports);
        }
        this
    }

    /// What the window shows now.
    #[must_use]
    pub fn snapshot(&self, ports: &Ports<'_>) -> Snapshot {
        let count = |pending: bool| {
            let n = self
                .slots
                .values()
                .filter(|s| pending == (**s == Slot::Pending))
                .count();
            u32::try_from(n).unwrap_or(u32::MAX)
        };
        Snapshot {
            revision: self.revision,
            phase: self.phase,
            recorded_ms: self.recorded_ms,
            segments: count(true).saturating_add(count(false)),
            pending: count(true),
            text: self.text.clone(),
            error: self.error.clone(),
            notice: self.notice.clone(),
            model_error: self.model_error(ports),
            download: match self.fetch {
                Fetch::Running(received) => Some(Download {
                    received_bytes: received,
                    total_bytes: self.source.as_ref().map_or(0, |s| s.bytes),
                }),
                Fetch::Idle | Fetch::Failed(_) => None,
            },
            library_revision: self.library_revision,
            microphone: self.microphone.clone(),
            learned: self.learned.clone(),
            partial: join(self.slots.values().filter_map(|s| match s {
                Slot::Heard(Some(text)) => Some(text.as_str()),
                Slot::Heard(None) | Slot::Pending | Slot::Failed(_) => None,
            })),
            raw_text: if self.phase == Phase::Finished {
                self.raw.clone()
            } else {
                None
            },
            post_processing: self.phase == Phase::Transcribing && self.cleaning.is_some(),
            entry_status: self.entry_status.clone(),
            changes: self.changes.clone(),
            vocabulary_view: self.vocabulary_view.clone(),
            meeting: self.meeting,
            others_error: self.others_error.clone(),
            archived: self.archived.clone(),
        }
    }

    /// Why the model is missing, unless it is downloading.
    fn model_error(&self, ports: &Ports<'_>) -> Option<String> {
        let path = ports.transcriber.missing_model()?;
        match &self.fetch {
            Fetch::Idle => Some(model_missing(&path)),
            Fetch::Running(_) => None,
            Fetch::Failed(reason) => Some(download_failed(reason)),
        }
    }

    /// Records how far the model's download has got and answers with the
    /// new snapshot; ignored unless a download is running.
    pub fn progress(&mut self, received: u64, ports: &Ports<'_>) -> Snapshot {
        if let Fetch::Running(bytes) = &mut self.fetch {
            *bytes = received;
            self.revision = self.revision.wrapping_add(1);
        }
        self.snapshot(ports)
    }

    /// Checks whether a model download may start now, returning its source
    /// without mutating the session.
    ///
    /// # Errors
    ///
    /// [`DictationError::LocalModel`] when there is no download source;
    /// [`DictationError::NoDownload`] when the model is already installed or a
    /// download is already running.
    pub fn download_source_ready(&self, ports: &Ports<'_>) -> Result<&Source, DictationError> {
        let Some(source) = &self.source else {
            return Err(DictationError::LocalModel);
        };
        if ports.transcriber.missing_model().is_none() || matches!(self.fetch, Fetch::Running(_)) {
            return Err(DictationError::NoDownload);
        }
        Ok(source)
    }

    /// Download model: starts the model's download again, in any phase.
    ///
    /// # Errors
    ///
    /// The model is a local file with no download source; the model is
    /// installed or already downloading.
    pub fn download_model(&mut self, ports: &Ports<'_>) -> Result<Job, DictationError> {
        let source = self.download_source_ready(ports)?.clone();
        self.fetch = Fetch::Running(0);
        Ok(Job(Work::Download(source)))
    }

    fn allow(&self, action: Action, allowed: &[Phase]) -> Result<(), DictationError> {
        if allowed.contains(&self.phase) {
            Ok(())
        } else {
            Err(DictationError::Illegal {
                action,
                phase: self.phase,
            })
        }
    }

    /// Empties the session (after its audio is cleared) and makes it Ready.
    fn reset(&mut self, ports: &Ports<'_>) {
        self.session = self.session.wrapping_add(1);
        self.slots.clear();
        self.next_index = 0;
        self.recorded_ms = 0;
        self.read_glossary(ports);
        self.text.clear();
        self.raw = None;
        self.error = None;
        self.notice = None;
        self.started = None;
        self.microphone = None;
        self.learned.clear();
        self.undo = None;
        self.meeting = false;
        self.tracks.clear();
        self.others_ms = 0;
        self.others_on = false;
        self.others_heard = false;
        self.others_error = None;
        self.archived = None;
        self.phase = Phase::Ready;
    }

    /// Reads the glossary and the learned list for the next recording's
    /// prompt, with the app terms as they are now.
    fn read_glossary(&mut self, ports: &Ports<'_>) {
        self.prompt_user_terms = glossary(self.vocabulary_order, ports);
        self.prompt_app_terms = self.app_terms.iter().map(|a| a.term.clone()).collect();
        self.prompt = Some(vocabulary::prompt_with_app_ordered(
            self.vocabulary_order,
            &self.app_terms,
            &self.prompt_user_terms,
        ));
    }

    /// New: an empty session, its glossary read afresh, the last session's
    /// audio deleted.
    ///
    /// # Errors
    ///
    /// Illegal while ready, recording, paused or transcribing; the old audio
    /// cannot be deleted.
    pub fn new_session(&mut self, ports: &Ports<'_>) -> Result<(), DictationError> {
        self.allow(Action::New, &[Phase::Idle, Phase::Finished, Phase::Failed])?;
        store::clear(ports.files).map_err(DictationError::Store)?;
        self.reset(ports);
        Ok(())
    }

    /// Discard: like New, from any phase that has a session and is not
    /// transcribing; a running recording is stopped and thrown away.
    ///
    /// # Errors
    ///
    /// Illegal while idle or transcribing; the audio cannot be deleted.
    pub fn discard(&mut self, ports: &Ports<'_>) -> Result<(), DictationError> {
        self.allow(
            Action::Discard,
            &[
                Phase::Ready,
                Phase::Recording,
                Phase::Paused,
                Phase::Finished,
                Phase::Failed,
            ],
        )?;
        store::clear(ports.files).map_err(DictationError::Store)?;
        if self.phase == Phase::Recording {
            // The recording is being thrown away, so a failure to stop
            // cleanly loses nothing.
            let _stopped = ports.recorder.stop();
            if self.others_on
                && let Some(system) = ports.system_audio
            {
                let _others = system.stop();
            }
        }
        self.reset(ports);
        Ok(())
    }

    /// Replaces process-local app terms, without changing session state or files.
    pub fn set_terms(&mut self, terms: Vec<AppTerm>) {
        self.app_terms = app_terms::normalize(terms);
    }

    /// Clears process-local app terms without changing session state.
    pub fn clear_terms(&mut self) {
        self.app_terms.clear();
    }

    /// Replaces the embedder's conversation turns with `turns`, oldest first
    /// and newest last, verbatim. They are per-conversation: this and
    /// [`Self::clear_context`] are the only things that change them, so New,
    /// Discard and recovery keep them. Called between sessions, it changes
    /// nothing else: no revision, no phase, no file, no event.
    pub fn set_context(&mut self, turns: Vec<String>) {
        self.context = turns;
    }

    /// Forgets the embedder's conversation turns: the next recording's cleanup
    /// glossary holds the user's terms alone. Like [`Self::set_context`], it
    /// changes nothing else.
    pub fn clear_context(&mut self) {
        self.context.clear();
    }

    /// Starts the microphone; shared by Record and Resume. It opens the input
    /// device the settings name, or the Mac's default when they name none;
    /// when the named device will not open it falls back once to the Mac's
    /// default and says so in the notice, leaving the setting as it is.
    /// Every attempt that reaches the microphone is written to
    /// [`store::MICROPHONE_LOG`].
    fn start(
        &mut self,
        action: Action,
        from: Phase,
        ports: &Ports<'_>,
    ) -> Result<(), DictationError> {
        self.allow(action, &[from])?;
        if self.lifecycle == ModelLifecycle::Managed {
            self.ensure_managed_speech_ready(ports)?;
        } else if ports.transcriber.missing_model().is_some() {
            let why = self.model_error(ports).unwrap_or(DOWNLOADING.to_string());
            return Err(DictationError::ModelMissing(why));
        }
        let saved = settings::load(ports.files);
        let split_ms = if self.meeting {
            meeting::split_ms(saved.silence_split_ms)
        } else {
            saved.silence_split_ms
        };
        let wanted = saved.input_device;
        let first = ports.recorder.start(&wanted, split_ms);
        let second = match &first {
            Err(_) if !wanted.is_empty() => Some(ports.recorder.start("", split_ms)),
            Ok(_) | Err(_) => None,
        };
        let error_text = |r: Option<&Result<String, PortError>>| match r {
            Some(Err(e)) => Some(e.to_string()),
            Some(Ok(_)) | None => None,
        };
        let mismatch = matches!(&first, Ok(name) if !wanted.is_empty() && *name != wanted);
        let result = match (&first, &second) {
            (Ok(name), _) => Ok((name.clone(), None)),
            (Err(_), Some(Ok(name))) => Ok((name.clone(), Some(input_fallback(&wanted, name)))),
            (Err(_), Some(Err(e))) | (Err(e), None) => Err(e.clone()),
        };
        let (opened, outcome) = match &result {
            Ok((name, None)) => (Some(name.as_str()), "opened"),
            Ok((name, Some(_))) => (Some(name.as_str()), "fallback"),
            Err(_) => (None, "failed"),
        };
        log(
            ports,
            &StartLine {
                event: "start",
                started: self.started.as_deref(),
                action: if action == Action::Record {
                    "record"
                } else if action == Action::RecordMeeting {
                    "meeting"
                } else {
                    "resume"
                },
                wanted: &wanted,
                opened,
                outcome,
                first_error: error_text(Some(&first)),
                second_error: error_text(second.as_ref()),
                mismatch,
                split_ms,
            },
        );
        let (name, notice) = result.map_err(DictationError::Recorder)?;
        self.microphone = Some(name);
        self.notice = notice;
        self.phase = Phase::Recording;
        Ok(())
    }

    /// Record: starts the first segment.
    ///
    /// # Errors
    ///
    /// Illegal unless ready; the model is missing; the microphone fails.
    pub fn record(&mut self, ports: &Ports<'_>) -> Result<(), DictationError> {
        self.record_as(Action::Record, ports)
    }

    /// Record or Record meeting: starts the first segment, from ready.
    fn record_as(&mut self, action: Action, ports: &Ports<'_>) -> Result<(), DictationError> {
        self.start(action, Phase::Ready, ports)?;
        let written: Vec<String> = self.app_terms.iter().map(|a| a.term.clone()).collect();
        if written != self.prompt_app_terms {
            self.prompt = Some(vocabulary::prompt_with_app_ordered(
                self.vocabulary_order,
                &self.app_terms,
                &self.prompt_user_terms,
            ));
            self.prompt_app_terms = written;
        }
        if let Some(lib) = ports.library
            && self.started.is_none()
        {
            let title = library::title(&lib.clock.now());
            // Losing it only means the entry is titled when it is archived.
            let _kept = ports.files.write(store::STARTED, title.as_bytes());
            self.started = Some(title);
        }
        Ok(())
    }

    /// Resume: starts another segment.
    ///
    /// # Errors
    ///
    /// Illegal unless paused; the model is missing; the microphone fails.
    pub fn resume(&mut self, ports: &Ports<'_>) -> Result<(), DictationError> {
        self.start(Action::Resume, Phase::Paused, ports)?;
        self.start_others(ports);
        Ok(())
    }

    /// Stops the microphone and turns what it captured into a pending
    /// segment, its audio saved for Retry. A microphone failure loses that
    /// segment and says so in the notice.
    fn close_segment(&mut self, ports: &Ports<'_>) -> Option<Job> {
        let captured = match ports.recorder.stop() {
            Ok(captured) => captured,
            Err(e) => {
                self.notice = Some(format!(
                    "The microphone stopped: {e}. The last part was not recorded."
                ));
                self.close_others(ports);
                return None;
            }
        };
        let job = self.close_captured(&captured, "stop", Track::You, ports);
        self.close_others(ports);
        Some(job)
    }

    /// Turns `captured`, closed by `cause` ("stop" or "silence"), into a
    /// pending segment, its audio saved for Retry.
    fn close_captured(
        &mut self,
        captured: &Captured,
        cause: &'static str,
        track: Track,
        ports: &Ports<'_>,
    ) -> Job {
        let profile = silence_profile(&captured.samples, captured.channels, captured.sample_rate);
        let peak = captured.samples.iter().fold(0.0_f32, |m, s| m.max(s.abs()));
        log(
            ports,
            &SegmentLine {
                event: "segment",
                started: self.started.as_deref(),
                device: match track {
                    Track::You => self.microphone.as_deref(),
                    Track::Others => Some(meeting::SYSTEM_AUDIO),
                },
                channels: captured.channels,
                sample_rate: captured.sample_rate,
                samples: captured.samples.len(),
                peak,
                cause,
                longest_silence_ms: profile.longest_silence_ms,
                quietest_rms: profile.quietest_rms,
                track: self.meeting.then(|| track.label()),
            },
        );
        let samples = to_mono_16k(captured);
        if track == Track::Others && samples.iter().any(|s| *s != 0.0) {
            self.others_heard = true;
        }
        let length = duration_ms(samples.len());
        let elapsed = match track {
            Track::You => &mut self.recorded_ms,
            Track::Others => &mut self.others_ms,
        };
        let start = *elapsed;
        *elapsed = start.saturating_add(length);
        let index = self.next_index;
        self.next_index = index.saturating_add(1);
        if self.meeting {
            let _: Option<(Track, u64)> = self.tracks.insert(index, (track, start));
        }
        let path = store::track_path(track, index);
        if let Err(e) = ports.files.write(&path, &encode_wav(&samples)) {
            self.notice = Some(format!("Could not keep this part's audio for Retry: {e}."));
        }
        let _: Option<Slot> = self.slots.insert(index, Slot::Pending);
        Job::segment(
            self.session,
            index,
            samples,
            self.prompt.clone(),
            self.lifecycle == ModelLifecycle::Managed,
        )
    }

    /// The recorder closed segments at a silence: each becomes a pending
    /// segment, exactly as Pause would close it, while recording goes on.
    pub fn split(&mut self, ports: &Ports<'_>) -> Option<Snapshot> {
        if self.phase != Phase::Recording {
            return None;
        }
        let mut closed: Vec<(Track, Captured)> = ports
            .recorder
            .take_closed()
            .into_iter()
            .map(|c| (Track::You, c))
            .collect();
        if self.others_on
            && let Some(system) = ports.system_audio
        {
            closed.extend(system.take_closed().into_iter().map(|c| (Track::Others, c)));
        }
        if closed.is_empty() {
            return None;
        }
        let jobs = closed
            .into_iter()
            .map(|(track, captured)| self.close_captured(&captured, "silence", track, ports))
            .collect();
        self.revision = self.revision.wrapping_add(1);
        self.queue(jobs, ports);
        Some(self.snapshot(ports))
    }

    /// Pause: closes the running segment. Returns it for transcription.
    ///
    /// # Errors
    ///
    /// Illegal unless recording.
    pub fn pause(&mut self, ports: &Ports<'_>) -> Result<Option<Job>, DictationError> {
        self.allow(Action::Pause, &[Phase::Recording])?;
        self.notice = None;
        let job = self.close_segment(ports);
        self.phase = Phase::Paused;
        Ok(job)
    }

    /// Done: closes the running segment, if any, and waits for every
    /// segment's text. Returns the closed segment for transcription.
    ///
    /// # Errors
    ///
    /// Illegal unless recording or paused.
    pub fn done(&mut self, ports: &Ports<'_>) -> Result<Option<Job>, DictationError> {
        self.allow(Action::Done, &[Phase::Recording, Phase::Paused])?;
        self.notice = None;
        let job = if self.phase == Phase::Recording {
            self.close_segment(ports)
        } else {
            None
        };
        self.phase = Phase::Transcribing;
        self.settle(ports);
        Ok(job)
    }

    /// Retry: reads each failed segment's audio back and returns them for
    /// transcription. A segment whose audio cannot be read fails again.
    ///
    /// # Errors
    ///
    /// Illegal unless failed; in [`ModelLifecycle::Managed`] mode, the model
    /// is downloading, missing or not loaded.
    pub fn retry(&mut self, ports: &Ports<'_>) -> Result<Vec<Job>, DictationError> {
        self.allow(Action::Retry, &[Phase::Failed])?;
        if self.lifecycle == ModelLifecycle::Managed {
            self.ensure_managed_speech_ready(ports)?;
        }
        self.notice = None;
        self.error = None;
        let loaded_only = self.lifecycle == ModelLifecycle::Managed;
        let mut jobs = Vec::new();
        for (index, slot) in &mut self.slots {
            if !matches!(slot, Slot::Failed(_)) {
                continue;
            }
            let track = self.tracks.get(index).map_or(Track::You, |(t, _)| *t);
            let audio = ports
                .files
                .read(&store::track_path(track, *index))
                .map_err(|e| e.to_string());
            match audio.and_then(|bytes| decode_wav(&bytes).map_err(|e| e.to_string())) {
                Ok(samples) => {
                    *slot = Slot::Pending;
                    jobs.push(Job::segment(
                        self.session,
                        *index,
                        samples,
                        self.prompt.clone(),
                        loaded_only,
                    ));
                }
                Err(e) => *slot = Slot::Failed(format!("its audio could not be read: {e}")),
            }
        }
        self.phase = Phase::Transcribing;
        self.settle(ports);
        Ok(jobs)
    }

    /// Records a job's result and answers with the new snapshot. An
    /// outcome from a session that has since been discarded, for a segment
    /// that is not pending, or from the warm-up, is ignored; a summary
    /// written or an encode that succeeded bumps the library's revision.
    pub fn complete(&mut self, outcome: Outcome, ports: &Ports<'_>) -> Snapshot {
        self.record_outcome(outcome, ports);
        self.refresh_vocabulary(ports);
        self.snapshot(ports)
    }

    fn record_outcome(&mut self, outcome: Outcome, ports: &Ports<'_>) {
        match outcome.mark {
            Mark::Warm => {}
            // The entry's audio is audio.m4a now: the list names it.
            Mark::Encode => {
                if outcome.result.is_ok() {
                    self.bump_library();
                }
            }
            Mark::Download => self.downloaded(outcome.result, ports),
            Mark::Segment { session, index } => self.heard(session, index, outcome.result, ports),
            Mark::Summary => {
                if let Ok(Some(_)) = outcome.result {
                    self.bump_library();
                }
            }
            Mark::Cleanup { session } => self.cleaned(session, outcome.result, ports),
            Mark::EntryTranscribe { token } => self.heard_entry(token, outcome.result, ports),
            Mark::EntryCleanup { token } => self.cleaned_entry(token, outcome.result, ports),
            Mark::EntryNotes { token } => self.noted(token, outcome.result, ports),
        }
    }

    /// The cleanup model answered for `session`: finish with its reply when
    /// [`cleanup::accept_reply`] keeps it, and with Whisper's transcript
    /// otherwise. An accepted reply's learned terms are saved before the
    /// session finishes. Ignored unless that session is still waiting for it.
    fn cleaned(
        &mut self,
        session: u64,
        result: Result<Option<cleanup::Reply>, String>,
        ports: &Ports<'_>,
    ) {
        if session != self.session || self.phase != Phase::Transcribing {
            return;
        }
        let Some((raw, terms, app_terms)) = self.cleaning.take() else {
            return;
        };
        self.revision = self.revision.wrapping_add(1);
        let record = |label, kept, reply, error| CleanupRecord {
            label,
            raw: kept,
            reply,
            error,
        };
        let (text, record) = match result {
            Ok(reply) => {
                let reply = reply.unwrap_or_default();
                match cleanup::accept_reply_with_lexicon(
                    &raw,
                    &reply,
                    &terms,
                    &app_terms,
                    ports.lexicon,
                ) {
                    Ok((clean, learned)) => {
                        self.learn_terms(&learned, &learned, ports);
                        if clean == raw {
                            (clean, record(cleanup::UNCHANGED, None, None, None))
                        } else {
                            (clean, record(cleanup::CLEANED, Some(raw), None, None))
                        }
                    }
                    Err(r) => (raw, record(r.label(), None, Some(reply.transcript), None)),
                }
            }
            Err(e) => (raw, record(cleanup::FAILED, None, None, Some(e))),
        };
        self.finish(text, &record, ports);
    }

    /// The download finished: the model is in place (and warms up in
    /// [`ModelLifecycle::Eager`] mode, or stays cold in
    /// [`ModelLifecycle::Managed`] mode), or the download failed and the
    /// window offers it again.
    fn downloaded(&mut self, result: Result<Option<cleanup::Reply>, String>, ports: &Ports<'_>) {
        if !matches!(self.fetch, Fetch::Running(_)) {
            return;
        }
        self.revision = self.revision.wrapping_add(1);
        match result {
            Ok(_) => {
                self.fetch = Fetch::Idle;
                if self.lifecycle == ModelLifecycle::Eager {
                    self.queue(vec![Job(Work::Warm)], ports);
                }
            }
            Err(reason) => self.fetch = Fetch::Failed(reason),
        }
    }

    fn heard(
        &mut self,
        session: u64,
        index: u32,
        result: Result<Option<cleanup::Reply>, String>,
        ports: &Ports<'_>,
    ) {
        if session != self.session {
            return;
        }
        let Some(slot) = self.slots.get_mut(&index) else {
            return;
        };
        if *slot != Slot::Pending {
            return;
        }
        *slot = match result {
            Ok(text) => Slot::Heard(text.map(|reply| reply.transcript)),
            Err(e) => Slot::Failed(e),
        };
        self.revision = self.revision.wrapping_add(1);
        if self.phase == Phase::Transcribing {
            self.settle(ports);
        }
    }

    /// While transcribing: once no segment is pending, fail with the first
    /// failed segment's reason, send the transcript to the cleanup model
    /// (when the setting is on, there is a model and something was heard), or
    /// finish at once.
    fn settle(&mut self, ports: &Ports<'_>) {
        if self.slots.values().any(|s| *s == Slot::Pending) {
            return;
        }
        let total = self.slots.len();
        let mut texts = Vec::new();
        for (n, slot) in self.slots.values().enumerate() {
            match slot {
                Slot::Heard(Some(text)) => texts.push(text.as_str()),
                Slot::Failed(reason) => {
                    self.error = Some(format!(
                        "Part {} of {total} could not be transcribed: {reason}. Retry to try again.",
                        n.saturating_add(1)
                    ));
                    self.phase = Phase::Failed;
                    return;
                }
                Slot::Heard(None) | Slot::Pending => {}
            }
        }
        let text = if self.meeting {
            meeting::transcript(
                self.slots
                    .iter()
                    .filter_map(|(index, slot)| match slot {
                        Slot::Heard(Some(text)) => {
                            let (track, start_ms) =
                                self.tracks.get(index).copied().unwrap_or((Track::You, 0));
                            Some(meeting::Part {
                                track,
                                start_ms,
                                text,
                            })
                        }
                        Slot::Heard(None) | Slot::Pending | Slot::Failed(_) => None,
                    })
                    .collect(),
            )
        } else {
            join(texts)
        };
        if !self.meeting
            && !text.is_empty()
            && ports.cleaner.is_some()
            && settings::load(ports.files).cleanup
        {
            let mut terms = glossary(self.vocabulary_order, ports);
            terms.truncate(cleanup::MAX_TERMS);
            let mut app_terms = Vec::new();
            for app in &self.app_terms {
                if !terms
                    .iter()
                    .any(|t| t.to_lowercase() == app.term.to_lowercase())
                {
                    terms.push(app.term.clone());
                    app_terms.push(app.clone());
                }
            }
            let appended = append_context(&self.context, ports, &mut terms);
            self.recorded_context =
                library::RecordedContext::of(&self.context, appended, &self.app_terms);
            self.cleaning = Some((text.clone(), terms.clone(), app_terms.clone()));
            let job = Job(Work::Cleanup {
                session: self.session,
                text,
                terms,
                app_terms,
            });
            self.queue(vec![job], ports);
            return;
        }
        let record = CleanupRecord {
            label: cleanup::OFF,
            raw: None,
            reply: None,
            error: None,
        };
        self.recorded_context =
            library::RecordedContext::of(&self.context, Vec::new(), &self.app_terms);
        self.finish(text, &record, ports);
    }

    /// Finishes the session with transcript `text`: writes spoken shortcuts
    /// as glyphs and learned terms in their learned spelling, keeps it,
    /// copies it, and archives it with the cleanup pass's `record`.
    fn finish(&mut self, text: String, record: &CleanupRecord, ports: &Ports<'_>) {
        let whisper = record.raw.clone().unwrap_or_else(|| text.clone());
        let glyphs = if self.meeting {
            text.clone()
        } else {
            crate::shortcuts::to_glyphs(&text)
        };
        let glyphs = learn::enforce(&glyphs, &store::learned(ports.files).unwrap_or_default());
        let mut record = record;
        let archived;
        if glyphs != text && record.raw.is_none() {
            archived = CleanupRecord {
                raw: Some(text),
                ..record.clone()
            };
            record = &archived;
        }
        self.text = glyphs;
        self.raw = Some(whisper);
        self.phase = Phase::Finished;
        self.cleanup_outcome = record.label;
        // Losing it only means a relaunch offers Retry instead of the text.
        let _kept = store::save_transcript(ports.files, &self.text);
        self.notice = Some(if self.text.is_empty() {
            NOTHING_HEARD.to_string()
        } else if self.meeting {
            meeting::SAVED.to_string()
        } else {
            match ports.clipboard.write(&self.text) {
                Ok(()) => COPIED.to_string(),
                Err(e) => format!("Could not copy to the clipboard: {e}. Use Copy to try again."),
            }
        });
        let others_closed = self.tracks.values().any(|(t, _)| *t == Track::Others);
        if others_closed && !self.others_heard {
            self.others_error = Some(meeting::OTHERS_SILENT.to_string());
        }
        self.archive(ports, record);
    }

    fn bump_library(&mut self) {
        self.library_revision = self.library_revision.wrapping_add(1);
        self.revision = self.revision.wrapping_add(1);
    }

    /// With the library on, keeps the finished session (unless it heard
    /// nothing) as a new entry, removes its segments' audio, and queues the
    /// entry's encoding and, when summaries are on and a summarizer is
    /// attached, its summary. When the entry cannot be written the segments
    /// stay and nothing else changes.
    fn archive(&mut self, ports: &Ports<'_>, record: &CleanupRecord) {
        let Some(lib) = ports.library else {
            if settings::load(ports.files).keep_segments
                && let Err(e) = store::keep_segments(ports.files)
                && let Some(notice) = self.notice.as_mut()
            {
                let _written = write!(notice, " Could not keep troubleshooting audio: {e}.");
            }
            return;
        };
        if self.text.is_empty() {
            return;
        }
        let title = self
            .started
            .clone()
            .unwrap_or_else(|| library::title(&lib.clock.now()));
        let settings = settings::load(ports.files);
        let Ok(archived) = library::archive(
            ports.files,
            &title,
            &self.text,
            record,
            self.recorded_context.as_ref(),
            settings.keep_segments,
            self.meeting.then_some(&self.tracks),
        ) else {
            return;
        };
        self.archived = Some(archived.id.clone());
        store::remove_segments(ports.files);
        if let (Some(e), Some(notice)) = (&archived.keep_error, self.notice.as_mut()) {
            let _written = write!(notice, " Could not keep the exact audio of the parts: {e}.");
        }
        self.bump_library();
        let mut jobs: Vec<Job> = archived
            .audio
            .iter()
            .map(|name| {
                Job(Work::Encode {
                    id: archived.id.clone(),
                    name,
                })
            })
            .collect();
        if settings.summaries && lib.summarizer.is_some() {
            jobs.push(Job(Work::Summary {
                id: archived.id.clone(),
                text: self.text.clone(),
            }));
        }
        // Last: the notes take longest, so the title's summary does not wait.
        if self.meeting {
            jobs.extend(self.notes_after_meeting(&archived.id, ports));
        }
        self.queue(jobs, ports);
        if self.clear_old(lib, ports) {
            self.bump_library();
        }
    }

    /// The automatic clearing: with `trash_after_days` set, moves every
    /// listed entry more than that many days older than the clock
    /// ([`library::expired`]) to the Trash, except the one the window shows.
    /// Answers whether any went. An entry that will not go is left for the
    /// next time.
    fn clear_old(&self, lib: Library<'_>, ports: &Ports<'_>) -> bool {
        let days = settings::load(ports.files).trash_after_days;
        if days == 0 {
            return false;
        }
        let mut cleared = false;
        for id in library::expired(ports.files, &lib.clock.now(), days) {
            if self.shown.as_deref() != Some(id.as_str())
                && ports.files.trash(&library::folder(&id)).is_ok()
            {
                cleared = true;
            }
        }
        cleared
    }

    /// Moves library entry `id` to the user's Trash ([`Self::delete_entries`]
    /// with that one id, so it is held for Undo first) and bumps the library
    /// revision, so every window lists the library again. Legal in every
    /// phase: an entry is apart from the session, which it never touches.
    ///
    /// # Errors
    ///
    /// [`DictationError::NotInLibrary`], touching nothing: the library is off
    /// or `id` names no entry the library lists. [`DictationError::Trash`]:
    /// the entry cannot be moved to the Trash.
    pub fn delete_entry(&mut self, id: &str, ports: &Ports<'_>) -> Result<(), DictationError> {
        self.delete_entries(&[id.to_string()], ports)
    }

    /// Moves the library entries `ids` out of the library, each in one
    /// rename into [`library::HOLDING`], where [`Action::UndoDelete`] can put
    /// them back until [`Action::FinishDelete`], the next delete or the next
    /// launch moves them on to the user's Trash. Every id is checked before
    /// anything moves, and exactly the checked ids move (each once). The
    /// entries an earlier delete still holds go on to the Trash first. Bumps
    /// the library revision when any moved. Legal in every phase.
    ///
    /// # Errors
    ///
    /// Each touching nothing: [`DictationError::BadRequest`]: `ids` is
    /// empty; [`DictationError::NotInLibrary`]: the library is off, or an id
    /// names no entry the library lists. [`DictationError::Trash`]: none
    /// could be moved; [`DictationError::PartlyTrashed`]: some were (they are
    /// held for Undo) and the rest were not.
    pub fn delete_entries(
        &mut self,
        ids: &[String],
        ports: &Ports<'_>,
    ) -> Result<(), DictationError> {
        if ids.is_empty() {
            return Err(DictationError::BadRequest(Action::DeleteEntries));
        }
        if ports.library.is_none() {
            return Err(DictationError::NotInLibrary);
        }
        let mut checked: Vec<&str> = Vec::new();
        for id in ids {
            if !library::listed(ports.files, id) {
                return Err(DictationError::NotInLibrary);
            }
            if !checked.contains(&id.as_str()) {
                checked.push(id);
            }
        }
        // Only the newest delete can be undone; one the Trash refuses now
        // stays held until the next launch.
        let _earlier = self.commit_held(ports);
        let mut moved = Vec::new();
        let mut failed = None;
        for id in &checked {
            match library::hold(ports.files, id) {
                Ok(()) => moved.push((*id).to_string()),
                Err(e) => {
                    let _first = failed.get_or_insert(e);
                }
            }
        }
        let count = moved.len();
        if count > 0 {
            self.held = moved;
            self.bump_library();
        }
        match failed {
            None => Ok(()),
            Some(e) if count == 0 => Err(DictationError::Trash(e)),
            Some(reason) => Err(DictationError::PartlyTrashed {
                moved: count,
                of: checked.len(),
                reason,
            }),
        }
    }

    /// Undo of the last delete: puts every entry it holds back into the
    /// library and bumps the library revision. Nothing moves when any of
    /// their ids is in the library again (fail closed).
    ///
    /// # Errors
    ///
    /// [`DictationError::NothingToUndo`]: no delete is held;
    /// [`DictationError::UndoTaken`], touching nothing: a folder in the
    /// library has one of the ids; [`DictationError::Undo`]: the library
    /// cannot be read (touching nothing), or an entry cannot be moved back
    /// (those before it are back, and it and the rest stay held).
    pub fn undo_delete(&mut self, ports: &Ports<'_>) -> Result<(), DictationError> {
        if self.held.is_empty() {
            return Err(DictationError::NothingToUndo);
        }
        let taken = library::taken(ports.files).map_err(DictationError::Undo)?;
        if let Some(id) = self.held.iter().find(|id| taken.contains(*id)) {
            return Err(DictationError::UndoTaken(id.clone()));
        }
        let held = std::mem::take(&mut self.held);
        for (i, id) in held.iter().enumerate() {
            if let Err(e) = library::unhold(ports.files, id) {
                self.held = held.iter().skip(i).cloned().collect();
                if i > 0 {
                    self.bump_library();
                }
                return Err(DictationError::Undo(e));
            }
        }
        self.bump_library();
        Ok(())
    }

    /// The Undo of the last delete lapsed: the entries it holds go on to
    /// the user's Trash. Nothing to do when none is held. The library does
    /// not change, so nothing is bumped but the revision.
    ///
    /// # Errors
    ///
    /// [`DictationError::Trash`]: an entry could not be moved to the Trash
    /// (it stays held, and the next launch tries again).
    pub fn finish_delete(&mut self, ports: &Ports<'_>) -> Result<(), DictationError> {
        self.commit_held(ports).map_err(DictationError::Trash)
    }

    /// Moves every entry the last delete holds to the Trash, keeping (for
    /// Undo) those that would not go.
    fn commit_held(&mut self, ports: &Ports<'_>) -> Result<(), PortError> {
        let mut first = None;
        let mut kept = Vec::new();
        for id in std::mem::take(&mut self.held) {
            if let Err(e) = ports.files.trash(&library::held_folder(&id)) {
                kept.push(id);
                let _first = first.get_or_insert(e);
            }
        }
        self.held = kept;
        first.map_or(Ok(()), Err)
    }

    /// Renames a library entry: `text` is an [`EntryRename`] as JSON. Its
    /// name, on one line ([`library::clean_name`]), replaces the entry's
    /// summary for good (a model summary that lands later is dropped), and
    /// the library revision is bumped. Legal in every phase; the session is
    /// untouched.
    ///
    /// # Errors
    ///
    /// Each touching nothing: [`DictationError::BadRequest`]: `text` is not an
    /// [`EntryRename`]; [`DictationError::EmptyName`]: the name is blank;
    /// [`DictationError::NotInLibrary`]: the library is off or the id names no
    /// entry it lists; [`DictationError::Rename`]: entry.json cannot be
    /// rewritten.
    pub fn rename_entry(&mut self, text: &str, ports: &Ports<'_>) -> Result<(), DictationError> {
        let rename: EntryRename = request(Action::RenameEntry, text)?;
        let name = library::clean_name(&rename.name).ok_or(DictationError::EmptyName)?;
        if ports.library.is_none()
            || !library::rename(ports.files, &rename.id, &name).map_err(DictationError::Rename)?
        {
            return Err(DictationError::NotInLibrary);
        }
        self.bump_library();
        Ok(())
    }

    /// Copy: puts `text` (the transcript as the user edited it) on the
    /// clipboard, learns the user's corrections to the transcript shown
    /// ([`Self::learn_from`]) and keeps `text` as the transcript.
    ///
    /// # Errors
    ///
    /// Illegal unless finished; the clipboard cannot be written.
    pub fn copy(&mut self, text: &str, ports: &Ports<'_>) -> Result<(), DictationError> {
        self.allow(Action::Copy, &[Phase::Finished])?;
        ports
            .clipboard
            .write(text)
            .map_err(DictationError::Clipboard)?;
        self.keep_and_learn(text, ports);
        self.notice = Some(COPIED.to_string());
        Ok(())
    }

    /// Accept: the user accepted `text` (the transcript as they edited it):
    /// learns from the edits exactly as Copy does, without writing the
    /// clipboard or setting a notice.
    ///
    /// # Errors
    ///
    /// Illegal unless finished.
    pub fn accept(&mut self, text: &str, ports: &Ports<'_>) -> Result<(), DictationError> {
        self.allow(Action::Accept, &[Phase::Finished])?;
        self.keep_and_learn(text, ports);
        Ok(())
    }

    /// Learns from `text`, then keeps it as the transcript.
    fn keep_and_learn(&mut self, text: &str, ports: &Ports<'_>) {
        self.learn_from(text, ports);
        text.clone_into(&mut self.text);
        let _kept = store::save_transcript(ports.files, text);
    }

    /// Learns the corrections from the transcript shown to `edited` into
    /// the learned list ([`store::learned_path`]) and logs what happened.
    /// Nothing happens when there is no correction; the learned terms and
    /// the undo list change only when the list is saved.
    fn learn_from(&mut self, edited: &str, ports: &Ports<'_>) {
        let found = learn::candidates_with_lexicon(&self.text, edited, ports.lexicon);
        let terms = learn::select_terms(&found);
        self.learn_terms(&found, &terms, ports);
    }

    /// Learns `found` (the terms the edit qualified for) under `terms` (the
    /// spellings to save) into the learned list ([`store::learned_path`]),
    /// and logs what happened. Nothing happens when there is no correction;
    /// the learned terms and the undo list change only when the list is
    /// saved.
    fn learn_terms(&mut self, found: &[String], terms: &[String], ports: &Ports<'_>) {
        if let Some((placed, list)) = remember_terms(found, terms, self.started.as_deref(), ports) {
            self.learned = placed;
            self.undo = Some(list);
        }
    }

    /// Undo learning: restores the learned list ([`store::learned_path`]) as
    /// it was before the last learning Copy and forgets the terms it learned;
    /// with nothing to undo it changes nothing.
    ///
    /// # Errors
    ///
    /// Illegal unless finished; the learned list cannot be written.
    pub fn undo_learn(&mut self, ports: &Ports<'_>) -> Result<(), DictationError> {
        self.allow(Action::UndoLearn, &[Phase::Finished])?;
        let Some(prior) = &self.undo else {
            return Ok(());
        };
        let saved = store::save_learned(ports.files, prior);
        let path = store::learned_path(ports.files);
        log_learning(
            ports,
            &UndoLine {
                event: "undo",
                started: self.started.as_deref(),
                path: &path,
                removed: &self.learned,
                outcome: if saved.is_ok() {
                    "restored"
                } else {
                    "write_failed"
                },
                error: saved.as_ref().err().map(ToString::to_string),
            },
        );
        saved.map_err(DictationError::Learning)?;
        self.learned.clear();
        self.undo = None;
        Ok(())
    }
}
