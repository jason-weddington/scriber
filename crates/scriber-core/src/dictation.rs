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
//! then goes through [`crate::decimals::normalize`],
//! [`crate::shortcuts::to_glyphs`] and the learned spellings
//! ([`learn::enforce`]). Copy, Accept and an accepted cleanup learn the user's
//! corrections and the words the speaker spelled out into the learned list
//! ([`store::learned_path`]); Undo learning forgets them. An illegal
//! action returns [`DictationError::Illegal`] and changes nothing.

use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;
use std::sync::Mutex;

use crate::app_terms::{self, AppTerm, RankedTerm};
use crate::audio::{decode_wav, duration_ms, encode_wav, to_mono_16k};
use crate::cleanup;
use crate::context;
use crate::download::{self, Source};
use crate::learn;
use crate::level::silence_profile;
use crate::library::{self, CleanupRecord, clean_summary, entry_path, valid_id};
use crate::model::{Action, Download, Phase, Snapshot};
use crate::ports::{Captured, Library, PortError, Ports, TranscribeHint};
use crate::settings;
use crate::speech::{HintBudgets, SpeechModel};
use crate::store;
use crate::sync::lock;
use crate::transcript::{is_silent, join, kept_transcription, trim_trailing_silence};
use crate::vocabulary::{self, VocabularyOrder};
use serde::Serialize;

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

/// Which kind of background work a [`Job`] performs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JobKind {
    /// Loads the speech model into memory.
    Warm,
    /// Downloads the speech model artifact.
    Download,
    /// Transcribes a recorded audio segment.
    Segment,
    /// Encodes a library entry's WAV audio to M4A.
    Encode,
    /// Summarizes a library entry with a local language model.
    Summary,
    /// Runs local-AI post-processing cleanup on a finished transcript.
    Cleanup,
}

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
    /// Download the model to its captured normalized destination.
    Download {
        id: u64,
        model: SpeechModel,
        configured: String,
        target: String,
        source: Source,
    },
    /// Transcribe segment `index` of session `session`.
    Segment {
        session: u64,
        index: u32,
        samples: Vec<f32>,
        hint: TranscribeHint,
        loaded_only: bool,
    },
    /// Encode library entry `id`'s audio.wav as audio.m4a.
    Encode { id: String },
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
}

/// Which job an outcome is for.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Mark {
    Warm,
    Download {
        id: u64,
        model: SpeechModel,
        target: String,
    },
    Segment {
        session: u64,
        index: u32,
    },
    Encode,
    Summary,
    Cleanup {
        session: u64,
    },
}

impl Job {
    fn segment(
        session: u64,
        index: u32,
        samples: Vec<f32>,
        hint: TranscribeHint,
        loaded_only: bool,
    ) -> Self {
        Self(Work::Segment {
            session,
            index,
            samples,
            hint,
            loaded_only,
        })
    }

    /// Whether this job uses the speech model (`Warm` or `Segment`), for
    /// tracking outstanding speech work across lifecycle operations.
    #[must_use]
    pub fn uses_speech_model(&self) -> bool {
        matches!(self.0, Work::Warm | Work::Segment { .. })
    }

    /// Which kind of background work this job performs.
    #[must_use]
    pub const fn kind(&self) -> JobKind {
        match self.0 {
            Work::Warm => JobKind::Warm,
            Work::Download { .. } => JobKind::Download,
            Work::Segment { .. } => JobKind::Segment,
            Work::Encode { .. } => JobKind::Encode,
            Work::Summary { .. } => JobKind::Summary,
            Work::Cleanup { .. } => JobKind::Cleanup,
        }
    }

    fn mark(&self) -> Mark {
        match &self.0 {
            Work::Warm => Mark::Warm,
            Work::Download {
                id, model, target, ..
            } => Mark::Download {
                id: *id,
                model: *model,
                target: target.clone(),
            },
            Work::Segment { session, index, .. } => Mark::Segment {
                session: *session,
                index: *index,
            },
            Work::Encode { .. } => Mark::Encode,
            Work::Summary { .. } => Mark::Summary,
            Work::Cleanup { session, .. } => Mark::Cleanup { session: *session },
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
    /// arrives (see [`download::fetch_to`]). The warm-up's outcome changes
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
            Work::Download {
                id: _,
                model,
                configured,
                target,
                source,
            } => {
                let report = download::fetch_to_report(
                    target,
                    source,
                    ports.files,
                    ports.downloader,
                    progress,
                );
                log_model(
                    ports,
                    &DownloadLine {
                        event: "download",
                        model: *model,
                        configured,
                        target,
                        partial: report.partial.as_deref(),
                        outcome: if report.result.is_ok() {
                            "downloaded"
                        } else {
                            "failed"
                        },
                        error: report.result.as_ref().err().cloned(),
                    },
                );
                report.result.map(|()| None)
            }
            Work::Segment { samples, .. } if is_silent(samples) => Ok(None),
            Work::Segment {
                samples,
                hint,
                loaded_only,
                ..
            } => {
                let heard_audio = trim_trailing_silence(samples);
                let decoded = if *loaded_only {
                    ports.transcriber.transcribe_loaded(heard_audio, hint)
                } else {
                    ports.transcriber.transcribe(heard_audio, hint)
                };
                decoded
                    .map(|transcription| {
                        kept_transcription(heard_audio, &transcription).map(cleanup::Reply::new)
                    })
                    .map_err(|e| e.to_string())
            }
            Work::Encode { id } => encode(id, ports).map(|()| None),
            Work::Summary { id, text } => {
                summarize(id, text, ports).map(|summary| Some(cleanup::Reply::new(summary)))
            }
            Work::Cleanup {
                text,
                terms,
                app_terms,
                ..
            } => match ports.cleaner {
                None => Err(CLEANUP_OFF.to_string()),
                Some(cleaner) => cleaner
                    .clean(
                        &settings::load(ports.files).cleanup_model,
                        cleanup::PROMPT,
                        &cleanup::request(text, terms, app_terms),
                    )
                    .map(Some)
                    .map_err(|e| e.to_string()),
            },
        };
        Outcome {
            mark: self.mark(),
            result,
        }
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

/// Encodes entry `id`'s audio.wav as audio.m4a, removing whichever of the
/// two is not kept (ignoring a failure to remove it).
fn encode(id: &str, ports: &Ports<'_>) -> Result<(), String> {
    let library = library_for(id, ports)?;
    let (wav, m4a) = (entry_path(id, "audio.wav"), entry_path(id, "audio.m4a"));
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

/// A job's result, for [`Dictation::complete`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    mark: Mark,
    result: Result<Option<cleanup::Reply>, String>,
}

impl Outcome {
    /// When this outcome is a download that verified and promoted bytes to its
    /// captured target, returns `(model, target)`.
    #[must_use]
    pub fn promoted_download(&self) -> Option<(SpeechModel, &str)> {
        match &self.mark {
            Mark::Download { model, target, .. } if self.result.is_ok() => {
                Some((*model, target.as_str()))
            }
            Mark::Download { .. }
            | Mark::Warm
            | Mark::Segment { .. }
            | Mark::Encode
            | Mark::Summary
            | Mark::Cleanup { .. } => None,
        }
    }
}

/// An in-flight model download with its captured identity and destination.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ActiveFetch {
    id: u64,
    model: SpeechModel,
    target: String,
    total_bytes: u64,
    received_bytes: u64,
}

/// The speech model's download.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
enum Fetch {
    /// Not running: the model is installed, or nothing has started it.
    #[default]
    Idle,
    /// Running, for one captured model and normalized destination.
    Running(ActiveFetch),
    /// Failed for one captured model and normalized destination.
    Failed {
        model: SpeechModel,
        target: String,
        reason: String,
    },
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
    model: SpeechModel,
    configured: &'a str,
    target: &'a str,
    partial: Option<&'a str>,
    outcome: &'static str,
}

/// A [`store::MODEL_LOG`] line for one download's outcome.
#[derive(Serialize)]
struct DownloadLine<'a> {
    event: &'static str,
    model: SpeechModel,
    configured: &'a str,
    target: &'a str,
    partial: Option<&'a str>,
    outcome: &'static str,
    error: Option<String>,
}

/// Writes `line` to [`store::MODEL_LOG`], best effort.
fn log_model(ports: &Ports<'_>, line: &impl Serialize) {
    if let Ok(text) = serde_json::to_string(line) {
        store::log_model(ports.files, &text);
    }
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

/// Keeps only the first case-insensitive occurrence of each term in `terms`.
fn dedup_case_insensitive(terms: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    terms
        .iter()
        .filter(|term| seen.insert(term.to_lowercase()))
        .cloned()
        .collect()
}

/// Every normalized explicit [`AppTerm`] from `ranked`, in rank order.
fn explicit_terms(ranked: &[RankedTerm]) -> Vec<AppTerm> {
    ranked
        .iter()
        .filter_map(|entry| match entry {
            RankedTerm::Term(app) => Some(app.clone()),
            RankedTerm::UserVocabulary => None,
        })
        .collect()
}

/// Expands `ranked` against the live user glossary `user`, keeping first
/// case-insensitive occurrence, preserving surviving [`AppTerm`] entries for
/// cleanup rendering/filtering, and stopping at `cap` entries when set.
fn expand_ranked(
    ranked: &[RankedTerm],
    user: &[String],
    cap: Option<usize>,
) -> (Vec<String>, Vec<AppTerm>) {
    let mut seen = HashSet::new();
    let mut terms = Vec::new();
    let mut app_terms = Vec::new();
    'outer: for entry in ranked {
        match entry {
            RankedTerm::Term(app) => {
                if cap.is_some_and(|max| terms.len() == max) {
                    break;
                }
                if seen.insert(app.term.to_lowercase()) {
                    terms.push(app.term.clone());
                    app_terms.push(app.clone());
                }
            }
            RankedTerm::UserVocabulary => {
                for term in user {
                    if cap.is_some_and(|max| terms.len() == max) {
                        break 'outer;
                    }
                    if seen.insert(term.to_lowercase()) {
                        terms.push(term.clone());
                    }
                }
            }
        }
    }
    (terms, app_terms)
}

/// Builds a capability-budgeted [`TranscribeHint`] from the prompt terms,
/// structured vocabulary terms, raw conversation turns, and model `budgets`.
#[must_use]
pub fn assemble_transcribe_hint(
    prompt_terms: &[String],
    vocab_terms: &[String],
    turns: &[String],
    budgets: HintBudgets,
) -> TranscribeHint {
    TranscribeHint {
        terms: budgets
            .vocab_max_terms
            .map(|max| vocab_terms.iter().take(max).cloned().collect())
            .unwrap_or_default(),
        prompt: budgets
            .prompt_max_chars
            .map(|max| vocabulary::prompt_for_budget(prompt_terms, max)),
        context: budgets
            .context_max_chars
            .and_then(|max| context::excerpt(turns, max)),
    }
}

/// Snapshot of an in-flight cleanup job: raw transcript, capped cleanup
/// request/filter inputs, and full frozen explicit learning exclusions.
#[derive(Debug)]
struct Cleaning {
    raw: String,
    terms: Vec<String>,
    app_terms: Vec<AppTerm>,
    learning_exclusions: Vec<String>,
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
    /// The user glossary snapshotted for standalone/default dictation sessions
    /// (`vocabulary.txt` + `learned.txt` under `vocabulary_order`).
    default_glossary: Option<Vec<String>>,
    /// Optional caller-ranked vocabulary override; `None` uses standalone
    /// Scriber's default glossary policy, while `Some(..)` (including empty)
    /// replaces it with explicit ranked terms and optional `UserVocabulary`
    /// markers.
    ranked_terms: Option<Vec<RankedTerm>>,
    text: String,
    /// Whisper's joined transcript of the finished session, before cleanup, spoken decimals, the shortcut glyphs and the learned spellings.
    raw: Option<String>,
    error: Option<String>,
    notice: Option<String>,
    /// Bumped by every applied action and every accepted result.
    revision: u64,
    /// The speech model's download.
    fetch: Fetch,
    /// Monotonic identifier for each started download job.
    next_download_id: u64,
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
    /// While the cleanup model works on the transcript: the raw transcript,
    /// capped request/filter inputs, and frozen explicit learning exclusions.
    cleaning: Option<Cleaning>,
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
    /// The user's saved speech model preference; `None` means Automatic.
    requested_model: Option<SpeechModel>,
}

impl Dictation {
    /// Runs one action from the window and answers with the new snapshot.
    /// `text` is the edited transcript for [`Action::Copy`] and [`Action::Accept`] and ignored
    /// otherwise. Segments the action closes go to the queue; one the queue
    /// refuses fails at once, so it can be retried.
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
        }?;
        self.revision = self.revision.wrapping_add(1);
        self.queue(jobs, ports);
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
    /// segment loads the model itself); when it is missing its download is,
    /// using the active catalog model's pinned source.
    #[must_use]
    pub fn launch(ports: &Ports<'_>) -> Self {
        Self::launch_from(ports.transcriber.active_model().source(), ports)
    }

    /// Captures the current model and normalized destination for one download
    /// job and marks [`Self::fetch`] running.
    fn begin_download(
        &mut self,
        source: Source,
        ports: &Ports<'_>,
    ) -> (Job, SpeechModel, String, String) {
        let model = ports.transcriber.active_model();
        let configured = settings::load(ports.files).model_folder;
        let target = store::model_path_for_in(&configured, model);
        self.next_download_id = self.next_download_id.wrapping_add(1);
        let id = self.next_download_id;
        self.fetch = Fetch::Running(ActiveFetch {
            id,
            model,
            target: target.clone(),
            total_bytes: source.bytes,
            received_bytes: 0,
        });
        let job = Job(Work::Download {
            id,
            model,
            configured: configured.clone(),
            target: target.clone(),
            source,
        });
        (job, model, configured, target)
    }

    /// [`Self::launch`], downloading the model from `source`.
    #[must_use]
    pub fn launch_from(source: Source, ports: &Ports<'_>) -> Self {
        let mut this = Self {
            source: Some(source.clone()),
            ..Self::recover(ports)
        };
        let job = if ports.transcriber.missing_model().is_some() {
            let (job, model, configured, target) = this.begin_download(source, ports);
            log_model(
                ports,
                &LaunchLine {
                    event: "launch",
                    model,
                    configured: &configured,
                    target: &target,
                    partial: None,
                    outcome: "download",
                },
            );
            job
        } else {
            let model = ports.transcriber.active_model();
            let configured = settings::load(ports.files).model_folder;
            let target = store::model_path_for_in(&configured, model);
            log_model(
                ports,
                &LaunchLine {
                    event: "launch",
                    model,
                    configured: &configured,
                    target: &target,
                    partial: None,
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

    /// Captures a capability-budgeted owned [`TranscribeHint`] for one segment
    /// enqueue according to the active model's [`HintBudgets`].
    fn transcribe_hint(&self, ports: &Ports<'_>) -> TranscribeHint {
        let budgets = ports.transcriber.active_model().spec().hint_budgets();
        if let Some(ranked) = &self.ranked_terms {
            let user = glossary(self.vocabulary_order, ports);
            let (terms, _) = expand_ranked(ranked, &user, None);
            assemble_transcribe_hint(&terms, &terms, &self.context, budgets)
        } else {
            let base = self.default_glossary.as_deref().unwrap_or_default();
            let mut vocab_terms = dedup_case_insensitive(base);
            let _appended = append_context(&self.context, ports, &mut vocab_terms);
            assemble_transcribe_hint(base, &vocab_terms, &self.context, budgets)
        }
    }

    /// Configures how `vocabulary.txt` and `learned.txt` are ordered in
    /// Whisper's prompt and AI cleanup's glossary. If a recovered failed or
    /// ready session already snapshotted its default glossary, it is rebuilt
    /// under `order`.
    #[must_use]
    pub fn with_vocabulary_order(mut self, order: VocabularyOrder, ports: &Ports<'_>) -> Self {
        self.vocabulary_order = order;
        if self.default_glossary.is_some() {
            self.default_glossary = Some(glossary(self.vocabulary_order, ports));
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

    /// Pure session-derived install-readiness facts, with no port calls or I/O.
    #[must_use]
    pub fn install_facts(&self) -> crate::updater::InstallFacts {
        let pending_count = self
            .slots
            .values()
            .filter(|slot| **slot == Slot::Pending)
            .count();
        crate::updater::InstallFacts {
            phase: self.phase,
            pending_transcriptions: u32::try_from(pending_count).unwrap_or(u32::MAX),
            post_processing: self.cleaning.is_some(),
            speech_model_download: matches!(self.fetch, Fetch::Running(_)),
            ..crate::updater::InstallFacts::default()
        }
    }

    /// Failure reason for the currently selected model and normalized
    /// destination, ignoring any stale failure from an earlier target.
    fn current_failure_reason(&self, ports: &Ports<'_>) -> Option<&str> {
        match &self.fetch {
            Fetch::Failed {
                model,
                target,
                reason,
            } => {
                let current_model = ports.transcriber.active_model();
                let current_target = store::model_path_for(ports.files, current_model);
                (*model == current_model && *target == current_target).then_some(reason.as_str())
            }
            Fetch::Idle | Fetch::Running(_) => None,
        }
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
        if matches!(self.fetch, Fetch::Running(_)) {
            return Err(DictationError::ModelMissing(DOWNLOADING.to_string()));
        }
        if let Some(path) = ports.transcriber.missing_model() {
            let why = match self.current_failure_reason(ports) {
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

    /// The saved speech model preference; `None` means Automatic.
    #[must_use]
    pub fn requested_model(&self) -> Option<SpeechModel> {
        self.requested_model
    }

    /// Updates the revisioned saved speech model preference. When `requested`
    /// differs from the current saved preference, advances `revision` and
    /// returns `Some(snapshot)`; when unchanged, returns `None` without
    /// changing `revision`.
    pub fn set_requested_model(
        &mut self,
        requested: Option<SpeechModel>,
        ports: &Ports<'_>,
    ) -> Option<Snapshot> {
        if self.requested_model == requested {
            return None;
        }
        self.requested_model = requested;
        self.revision = self.revision.wrapping_add(1);
        Some(self.snapshot(ports))
    }

    /// Commits a retargeted speech model preference and updated download
    /// `source` after persistence and release. Clears any stale failure, bumps
    /// `revision`, and in [`ModelLifecycle::Eager`] mode queues a warm-up (when
    /// installed) or a download (when missing).
    pub fn retarget_speech_model(
        &mut self,
        requested: Option<SpeechModel>,
        source: Source,
        ports: &Ports<'_>,
    ) -> Snapshot {
        self.requested_model = requested;
        self.source = Some(source.clone());
        self.fetch = Fetch::Idle;
        self.revision = self.revision.wrapping_add(1);
        if self.lifecycle == ModelLifecycle::Eager {
            if ports.transcriber.missing_model().is_some() {
                let (job, ..) = self.begin_download(source, ports);
                self.queue(vec![job], ports);
            } else {
                self.queue(vec![Job(Work::Warm)], ports);
            }
        }
        self.snapshot(ports)
    }

    /// The state found on disk: finished with the last session's kept
    /// transcript; failed with the segments of a session that never finished
    /// (a crash, a quit mid-transcription) waiting for Retry; or idle. It
    /// has no download source, so [`Action::DownloadModel`] is refused with
    /// [`DictationError::LocalModel`].
    #[must_use]
    pub fn recover(ports: &Ports<'_>) -> Self {
        let requested_model = SpeechModel::from_id(&settings::load(ports.files).speech_model);
        let mut this = Self {
            started: started(ports),
            requested_model,
            ..Self::default()
        };
        let stored = store::stored(ports.files).unwrap_or_default();
        if let Some(text) = store::transcript(ports.files) {
            this.slots = stored.iter().map(|i| (*i, Slot::Heard(None))).collect();
            this.text = text;
            this.phase = Phase::Finished;
        } else if !stored.is_empty() {
            this.slots = stored
                .iter()
                .map(|i| (*i, Slot::Failed("interrupted".to_string())))
                .collect();
            this.default_glossary = Some(glossary(this.vocabulary_order, ports));
            this.phase = Phase::Failed;
            this.error = Some(format!(
                "The last session was not transcribed. Retry to transcribe its {} recorded {}, or start a new session.",
                stored.len(),
                if stored.len() == 1 { "part" } else { "parts" }
            ));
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
            download: match &self.fetch {
                Fetch::Running(active) => Some(Download {
                    model: active.model,
                    received_bytes: active.received_bytes,
                    total_bytes: active.total_bytes,
                }),
                Fetch::Idle | Fetch::Failed { .. } => None,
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
            requested_model: self.requested_model,
            effective_model: ports.transcriber.active_model(),
        }
    }

    /// Why the model is missing, unless it is downloading.
    fn model_error(&self, ports: &Ports<'_>) -> Option<String> {
        let path = ports.transcriber.missing_model()?;
        if matches!(self.fetch, Fetch::Running(_)) {
            return None;
        }
        match self.current_failure_reason(ports) {
            Some(reason) => Some(download_failed(reason)),
            None => Some(model_missing(&path)),
        }
    }

    /// Records how far the model's download has got and answers with the
    /// new snapshot; ignored unless a download is running.
    pub fn progress(&mut self, received: u64, ports: &Ports<'_>) -> Snapshot {
        if let Fetch::Running(active) = &mut self.fetch {
            active.received_bytes = received;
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

    /// Download model: starts the model's download again, in any phase,
    /// resolving the current normalized destination.
    ///
    /// # Errors
    ///
    /// The model is a local file with no download source; the model is
    /// installed or already downloading.
    pub fn download_model(&mut self, ports: &Ports<'_>) -> Result<Job, DictationError> {
        let source = self.download_source_ready(ports)?.clone();
        let (job, ..) = self.begin_download(source, ports);
        Ok(job)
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
        self.default_glossary = Some(glossary(self.vocabulary_order, ports));
        self.text.clear();
        self.raw = None;
        self.error = None;
        self.notice = None;
        self.started = None;
        self.microphone = None;
        self.learned.clear();
        self.undo = None;
        self.phase = Phase::Ready;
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
        }
        self.reset(ports);
        Ok(())
    }

    /// Replaces process-local ranked vocabulary terms without changing session
    /// state, revision, events or files. An empty list is still an active
    /// override that omits the user glossary; call [`Self::clear_ranked_terms`]
    /// to restore standalone Scriber's default glossary policy.
    pub fn set_ranked_terms(&mut self, terms: Vec<RankedTerm>) {
        self.ranked_terms = Some(app_terms::normalize_ranked(terms));
    }

    /// Clears the process-local ranked vocabulary override, restoring standalone
    /// Scriber's default glossary policy without changing session state,
    /// revision, events or files.
    pub fn clear_ranked_terms(&mut self) {
        self.ranked_terms = None;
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
        let (wanted, split_ms) = (saved.input_device, saved.silence_split_ms);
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
        self.start(Action::Record, Phase::Ready, ports)?;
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
        self.start(Action::Resume, Phase::Paused, ports)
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
                return None;
            }
        };
        Some(self.close_captured(&captured, "stop", ports))
    }

    /// Turns `captured`, closed by `cause` ("stop" or "silence"), into a
    /// pending segment, its audio saved for Retry.
    fn close_captured(
        &mut self,
        captured: &Captured,
        cause: &'static str,
        ports: &Ports<'_>,
    ) -> Job {
        let profile = silence_profile(&captured.samples, captured.channels, captured.sample_rate);
        let peak = captured.samples.iter().fold(0.0_f32, |m, s| m.max(s.abs()));
        log(
            ports,
            &SegmentLine {
                event: "segment",
                started: self.started.as_deref(),
                device: self.microphone.as_deref(),
                channels: captured.channels,
                sample_rate: captured.sample_rate,
                samples: captured.samples.len(),
                peak,
                cause,
                longest_silence_ms: profile.longest_silence_ms,
                quietest_rms: profile.quietest_rms,
            },
        );
        let samples = to_mono_16k(captured);
        self.recorded_ms = self.recorded_ms.saturating_add(duration_ms(samples.len()));
        let index = self.next_index;
        self.next_index = index.saturating_add(1);
        if let Err(e) = store::save(ports.files, index, &encode_wav(&samples)) {
            self.notice = Some(format!("Could not keep this part's audio for Retry: {e}."));
        }
        let _: Option<Slot> = self.slots.insert(index, Slot::Pending);
        Job::segment(
            self.session,
            index,
            samples,
            self.transcribe_hint(ports),
            self.lifecycle == ModelLifecycle::Managed,
        )
    }

    /// The recorder closed segments at a silence: each becomes a pending
    /// segment, exactly as Pause would close it, while recording goes on.
    pub fn split(&mut self, ports: &Ports<'_>) -> Option<Snapshot> {
        if self.phase != Phase::Recording {
            return None;
        }
        let closed = ports.recorder.take_closed();
        if closed.is_empty() {
            return None;
        }
        let jobs = closed
            .into_iter()
            .map(|captured| self.close_captured(&captured, "silence", ports))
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
        let hint = self.transcribe_hint(ports);
        let loaded_only = self.lifecycle == ModelLifecycle::Managed;
        let mut jobs = Vec::new();
        for (index, slot) in &mut self.slots {
            if !matches!(slot, Slot::Failed(_)) {
                continue;
            }
            let audio = store::load(ports.files, *index).map_err(|e| e.to_string());
            match audio.and_then(|bytes| decode_wav(&bytes).map_err(|e| e.to_string())) {
                Ok(samples) => {
                    *slot = Slot::Pending;
                    jobs.push(Job::segment(
                        self.session,
                        *index,
                        samples,
                        hint.clone(),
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
    /// that is not pending, from the warm-up or from an encode, is ignored;
    /// a summary written bumps the library's revision.
    pub fn complete(&mut self, outcome: Outcome, ports: &Ports<'_>) -> Snapshot {
        self.record_outcome(outcome, ports);
        self.snapshot(ports)
    }

    fn record_outcome(&mut self, outcome: Outcome, ports: &Ports<'_>) {
        match outcome.mark {
            Mark::Warm | Mark::Encode => {}
            Mark::Download { id, model, target } => {
                self.downloaded(id, model, &target, outcome.result, ports);
            }
            Mark::Segment { session, index } => self.heard(session, index, outcome.result, ports),
            Mark::Summary => {
                if let Ok(Some(_)) = outcome.result {
                    self.bump_library();
                }
            }
            Mark::Cleanup { session } => self.cleaned(session, outcome.result, ports),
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
        let Some(cleaning) = self.cleaning.take() else {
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
                match cleanup::accept_reply_with_exclusions(
                    &cleaning.raw,
                    &reply,
                    &cleaning.terms,
                    &cleaning.app_terms,
                    &cleaning.learning_exclusions,
                    ports.lexicon,
                ) {
                    Ok((clean, learned)) => {
                        if !learned.is_empty() {
                            self.learn_terms(&learned, &learned, ports);
                        }
                        if clean == cleaning.raw {
                            (clean, record(cleanup::UNCHANGED, None, None, None))
                        } else {
                            (
                                clean,
                                record(cleanup::CLEANED, Some(cleaning.raw), None, None),
                            )
                        }
                    }
                    Err(r) => (
                        cleaning.raw,
                        record(r.label(), None, Some(reply.transcript), None),
                    ),
                }
            }
            Err(e) => (cleaning.raw, record(cleanup::FAILED, None, None, Some(e))),
        };
        self.finish(text, &record, ports);
    }

    /// The download finished: rechecks the captured `(model, target)` against
    /// the current active model and normalized destination. A current success
    /// warms up in [`ModelLifecycle::Eager`] mode (or stays cold in
    /// [`ModelLifecycle::Managed`]); a stale success clears progress without
    /// warming; a current failure sets `model_error`; a stale failure clears
    /// progress without polluting the new target's `model_error`.
    fn downloaded(
        &mut self,
        id: u64,
        model: SpeechModel,
        target: &str,
        result: Result<Option<cleanup::Reply>, String>,
        ports: &Ports<'_>,
    ) {
        if !matches!(&self.fetch, Fetch::Running(active) if active.id == id) {
            return;
        }
        self.revision = self.revision.wrapping_add(1);
        let current_model = ports.transcriber.active_model();
        let current_target = store::model_path_for(ports.files, current_model);
        let is_current = model == current_model && target == current_target;
        match (result, is_current) {
            (Ok(_), true) => {
                self.fetch = Fetch::Idle;
                if self.lifecycle == ModelLifecycle::Eager {
                    self.queue(vec![Job(Work::Warm)], ports);
                }
            }
            (Ok(_) | Err(_), false) => {
                self.fetch = Fetch::Idle;
            }
            (Err(reason), true) => {
                self.fetch = Fetch::Failed {
                    model,
                    target: target.to_string(),
                    reason,
                };
            }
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
        let text = join(texts);
        if !text.is_empty() && ports.cleaner.is_some() && settings::load(ports.files).cleanup {
            let user = glossary(self.vocabulary_order, ports);
            let (terms, app_terms, learning_exclusions, recorded_context) = if let Some(ranked) =
                &self.ranked_terms
            {
                let (terms, app_terms) = expand_ranked(ranked, &user, Some(cleanup::MAX_TERMS));
                let explicit = explicit_terms(ranked);
                let mut exclusions = Vec::new();
                for app in &explicit {
                    exclusions.push(app.term.clone());
                    if let Some(spoken) = &app.spoken {
                        exclusions.push(spoken.clone());
                    }
                }
                let recorded = library::RecordedContext::of(&self.context, Vec::new(), &explicit);
                (terms, app_terms, exclusions, recorded)
            } else {
                let mut terms = user;
                terms.truncate(cleanup::MAX_TERMS);
                let appended = append_context(&self.context, ports, &mut terms);
                let recorded = library::RecordedContext::of(&self.context, appended, &[]);
                (terms, Vec::new(), Vec::new(), recorded)
            };
            self.recorded_context = recorded_context;
            self.cleaning = Some(Cleaning {
                raw: text.clone(),
                terms: terms.clone(),
                app_terms: app_terms.clone(),
                learning_exclusions,
            });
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
        let explicit = self
            .ranked_terms
            .as_deref()
            .map(explicit_terms)
            .unwrap_or_default();
        self.recorded_context = library::RecordedContext::of(&self.context, Vec::new(), &explicit);
        self.finish(text, &record, ports);
    }

    /// Finishes the session with transcript `text`: normalizes spoken decimals,
    /// writes spoken shortcuts as glyphs and enforces learned spellings, keeps
    /// it, copies it, and archives it with the cleanup pass's `record`.
    fn finish(&mut self, text: String, record: &CleanupRecord, ports: &Ports<'_>) {
        let whisper = record.raw.clone().unwrap_or_else(|| text.clone());
        let normalized = crate::decimals::normalize(&text);
        let glyphs = crate::shortcuts::to_glyphs(&normalized);
        let final_text = learn::enforce(&glyphs, &store::learned(ports.files).unwrap_or_default());
        let mut record = record;
        let archived;
        if final_text != text && record.raw.is_none() {
            archived = CleanupRecord {
                raw: Some(text),
                ..record.clone()
            };
            record = &archived;
        }
        self.text = final_text;
        self.raw = Some(whisper);
        self.phase = Phase::Finished;
        // Losing it only means a relaunch offers Retry instead of the text.
        let _kept = store::save_transcript(ports.files, &self.text);
        self.notice = Some(if self.text.is_empty() {
            NOTHING_HEARD.to_string()
        } else {
            match ports.clipboard.write(&self.text) {
                Ok(()) => COPIED.to_string(),
                Err(e) => format!("Could not copy to the clipboard: {e}. Use Copy to try again."),
            }
        });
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
        ) else {
            return;
        };
        store::remove_segments(ports.files);
        if let (Some(e), Some(notice)) = (&archived.keep_error, self.notice.as_mut()) {
            let _written = write!(notice, " Could not keep the exact audio of the parts: {e}.");
        }
        self.bump_library();
        let mut jobs = Vec::new();
        if archived.audio {
            jobs.push(Job(Work::Encode {
                id: archived.id.clone(),
            }));
        }
        if settings.summaries && lib.summarizer.is_some() {
            jobs.push(Job(Work::Summary {
                id: archived.id,
                text: self.text.clone(),
            }));
        }
        self.queue(jobs, ports);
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
        if found.is_empty() {
            return;
        }
        let mut added = Vec::new();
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
                added.clone_from(&placed);
                self.learned = placed;
                self.undo = Some(list);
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
                started: self.started.as_deref(),
                path: &path,
                found,
                added: &added,
                outcome,
                error,
            },
        );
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

#[cfg(test)]
mod hint_tests {
    use super::assemble_transcribe_hint;
    use crate::ports::TranscribeHint;
    use crate::speech::HintBudgets;

    #[test]
    fn all_none_budgets_produce_empty_transcribe_hint() {
        let prompt_terms = vec!["Vortac".to_string(), "Scriber".to_string()];
        let vocab_terms = vec!["Vortac".to_string(), "StreamRecorder".to_string()];
        let turns = vec!["Discuss Vortac and StreamRecorder.".to_string()];
        let hint = assemble_transcribe_hint(
            &prompt_terms,
            &vocab_terms,
            &turns,
            HintBudgets {
                prompt_max_chars: None,
                vocab_max_terms: None,
                context_max_chars: None,
            },
        );
        assert_eq!(
            hint,
            TranscribeHint::default(),
            "all-None budgets produce an empty TranscribeHint"
        );
    }

    #[test]
    fn job_kind_classifies_all_six_work_variants_and_install_facts_reads_pure_state() {
        use super::{ActiveFetch, Cleaning, Dictation, Fetch, Job, JobKind, Slot, Work};
        use crate::model::Phase;
        use crate::speech::SpeechModel;
        use crate::updater::InstallFacts;

        let source = SpeechModel::WhisperLargeV3Turbo.source();
        let cases = [
            (Job(Work::Warm), JobKind::Warm, true),
            (
                Job(Work::Download {
                    id: 1,
                    model: SpeechModel::WhisperLargeV3Turbo,
                    configured: String::new(),
                    target: "models/m.gguf".to_string(),
                    source,
                }),
                JobKind::Download,
                false,
            ),
            (
                Job(Work::Segment {
                    session: 1,
                    index: 0,
                    samples: Vec::new(),
                    hint: TranscribeHint::default(),
                    loaded_only: false,
                }),
                JobKind::Segment,
                true,
            ),
            (
                Job(Work::Encode {
                    id: "20261026-140309".to_string(),
                }),
                JobKind::Encode,
                false,
            ),
            (
                Job(Work::Summary {
                    id: "20261026-140309".to_string(),
                    text: "hello".to_string(),
                }),
                JobKind::Summary,
                false,
            ),
            (
                Job(Work::Cleanup {
                    session: 1,
                    text: "hello".to_string(),
                    terms: Vec::new(),
                    app_terms: Vec::new(),
                }),
                JobKind::Cleanup,
                false,
            ),
        ];
        for (job, expected_kind, expected_speech) in cases {
            assert_eq!(job.kind(), expected_kind, "job kind classification");
            assert_eq!(
                job.uses_speech_model(),
                expected_speech,
                "uses_speech_model preserved"
            );
        }

        let mut dictation = Dictation::default();
        assert_eq!(
            dictation.install_facts(),
            InstallFacts::default(),
            "idle dictation has default install facts"
        );
        dictation.phase = Phase::Paused;
        let _s0 = dictation.slots.insert(0, Slot::Pending);
        let _s1 = dictation.slots.insert(1, Slot::Heard(Some("ok".into())));
        let _s2 = dictation.slots.insert(2, Slot::Pending);
        dictation.cleaning = Some(Cleaning {
            raw: "ok".into(),
            terms: Vec::new(),
            app_terms: Vec::new(),
            learning_exclusions: Vec::new(),
        });
        dictation.fetch = Fetch::Running(ActiveFetch {
            id: 1,
            model: SpeechModel::WhisperLargeV3Turbo,
            target: "models/m.gguf".into(),
            total_bytes: 10,
            received_bytes: 5,
        });
        assert_eq!(
            dictation.install_facts(),
            InstallFacts {
                phase: Phase::Paused,
                pending_transcriptions: 2,
                post_processing: true,
                speech_model_download: true,
                ..InstallFacts::default()
            },
            "install_facts reports phase, pending count, cleanup and active download without ports"
        );
    }
}
