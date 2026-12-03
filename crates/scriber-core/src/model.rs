//! The values the core hands to the app. Each one crosses the bridge as JSON,
//! so its serde shape is part of the contract in `docs/design.md`: field
//! names are camelCase, and unknown fields are refused rather than dropped.
//! `tests/serde_shapes.rs` pins every shape.

use std::fmt;

use serde::{Deserialize, Serialize};

/// Where a dictation session is. `docs/design.md` has the transition table.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Phase {
    /// The app has just started and no session exists.
    #[default]
    Idle,
    /// A session exists and nothing has been recorded yet.
    Ready,
    /// The microphone is capturing a segment.
    Recording,
    /// Between segments; earlier segments may still be transcribing.
    Paused,
    /// Done was clicked; waiting for the last segments' text.
    Transcribing,
    /// The transcript is ready.
    Finished,
    /// A segment could not be transcribed; Retry re-reads its audio.
    Failed,
}

impl fmt::Display for Phase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Idle => "idle",
            Self::Ready => "ready",
            Self::Recording => "recording",
            Self::Paused => "paused",
            Self::Transcribing => "transcribing",
            Self::Finished => "finished",
            Self::Failed => "failed",
        })
    }
}

/// What the user asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Action {
    /// Start a new, empty session.
    New,
    /// Start recording the first segment.
    Record,
    /// Close the current segment.
    Pause,
    /// Start recording another segment.
    Resume,
    /// Close the session and wait for its transcript.
    Done,
    /// Throw the session away.
    Discard,
    /// Transcribe the failed segments again from their saved audio.
    Retry,
    /// Copy the (possibly edited) transcript again.
    Copy,
    /// The user accepted this (possibly edited) transcript: learn from the edits exactly as Copy does, without writing the clipboard.
    Accept,
    /// Download the speech model again, after a download failed.
    DownloadModel,
    /// Forget the terms the last Copy learned, restoring the learned list
    /// as it was before it.
    UndoLearn,
    /// Move the library entry whose id is the action's text to the Trash
    /// (held for [`Action::UndoDelete`] first). Legal in every phase: an
    /// entry is apart from the session.
    DeleteEntry,
    /// Move the library entries whose ids are the action's text, a JSON
    /// array of strings, to the Trash, like [`Action::DeleteEntry`]. Legal in
    /// every phase.
    DeleteEntries,
    /// Put the entries the last delete moved back into the library, while
    /// they are still held. Legal in every phase.
    UndoDelete,
    /// The Undo of the last delete lapsed: move the entries it holds on to
    /// the user's Trash. Legal in every phase.
    FinishDelete,
    /// The window shows the library entry whose id is the action's text
    /// (`""`: none), which the automatic clearing never moves. Legal in every
    /// phase.
    ShowEntry,
    /// Rename a library entry: the action's text is an [`EntryRename`] as
    /// JSON. Legal in every phase.
    RenameEntry,
    /// Write a library entry as Markdown to a file the user chose: the
    /// action's text is an [`EntryExport`] as JSON. Legal in every phase.
    ExportEntry,
    /// Show the folder of the library entry whose id is the action's text
    /// in the Finder. Legal in every phase.
    RevealEntry,
    /// Save a library entry's transcript as the user edited it, learning
    /// from the edits as Copy does: the action's text is an [`EntryEdit`] as
    /// JSON. Legal in every phase.
    EditEntry,
    /// Clean up the library entry whose id is the action's text again with
    /// the local model, as a background job. Refused while dictating.
    CleanEntry,
    /// Transcribe the kept audio of the library entry whose id is the
    /// action's text again, then clean it up when cleanup is on, as a
    /// background job. Refused while dictating.
    TranscribeEntry,
    /// Show the word-level changes from Whisper's text to the transcript:
    /// the action's text is an entry's id, `session` for the finished
    /// session, or `""` for none. Legal in every phase.
    ShowChanges,
    /// Show the vocabulary editor: [`Snapshot::vocabulary_view`] carries the
    /// glossary's and the learned list's terms, read again after every
    /// action and job outcome, until [`Action::CloseVocabulary`]. Legal in
    /// every phase.
    OpenVocabulary,
    /// Hide the vocabulary editor: [`Snapshot::vocabulary_view`] is `None`
    /// again. Legal in every phase.
    CloseVocabulary,
    /// Add a term to the glossary or the learned list: the action's text is
    /// a [`TermAdd`] as JSON. Legal in every phase.
    AddTerm,
    /// Remove a term from the glossary or the learned list: the action's
    /// text is a [`TermRemove`] as JSON. Legal in every phase.
    RemoveTerm,
    /// Move the learned term that is the action's text into the glossary.
    /// Legal in every phase.
    PromoteTerm,
    /// Open the Accessibility pane of System Settings
    /// ([`crate::menubar::ACCESSIBILITY_PANE`]), where the user lets Scriber
    /// paste into the app they were using. Legal in every phase.
    OpenAccessibility,
    /// Record a meeting: like [`Action::Record`] from ready, capturing the
    /// microphone and the Mac's system audio as two tracks
    /// ([`crate::meeting`]). Legal only when ready.
    RecordMeeting,
    /// Write library entry `text`'s meeting notes again with the cleanup
    /// backend, as a job ([`crate::meeting::PROMPT`]). Legal outside
    /// dictation, on a meeting the library lists, while no other redo runs.
    WriteNotes,
    /// Copy library entry `text`'s meeting notes to the clipboard. Legal in
    /// every phase.
    CopyNotes,
    /// Open the Screen & System Audio Recording pane of System Settings
    /// ([`crate::meeting::AUDIO_CAPTURE_PANE`]), where the user lets Scriber
    /// hear other apps. Legal in every phase.
    OpenAudioCapture,
}

impl fmt::Display for Action {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::New => "start a new session",
            Self::Record => "record",
            Self::Pause => "pause",
            Self::Resume => "resume",
            Self::Done => "finish",
            Self::Discard => "discard",
            Self::Retry => "retry",
            Self::Copy => "copy",
            Self::Accept => "accept",
            Self::DownloadModel => "download the speech model",
            Self::UndoLearn => "undo learning",
            Self::DeleteEntry => "delete the recording",
            Self::DeleteEntries => "delete the recordings",
            Self::UndoDelete => "undo the move to the Trash",
            Self::FinishDelete => "finish the move to the Trash",
            Self::ShowEntry => "show the recording",
            Self::RenameEntry => "rename the recording",
            Self::ExportEntry => "export the recording",
            Self::RevealEntry => "show the recording in the Finder",
            Self::EditEntry => "edit the recording",
            Self::CleanEntry => "clean up the recording again",
            Self::TranscribeEntry => "transcribe the recording again",
            Self::ShowChanges => "show the changes",
            Self::OpenVocabulary => "open the vocabulary",
            Self::CloseVocabulary => "close the vocabulary",
            Self::AddTerm => "add the term",
            Self::RemoveTerm => "remove the term",
            Self::PromoteTerm => "move the term to the vocabulary",
            Self::OpenAccessibility | Self::OpenAudioCapture => "open System Settings",
            Self::RecordMeeting => "record a meeting",
            Self::WriteNotes => "write the notes",
            Self::CopyNotes => "copy the notes",
        })
    }
}

/// Everything the window shows about the session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Snapshot {
    /// Grows with every change. Commands and events can arrive out of order,
    /// so the window keeps the snapshot with the highest revision.
    pub revision: u64,
    /// Where the session is.
    pub phase: Phase,
    /// Milliseconds of audio in the session's closed segments. The window
    /// adds the running segment's time itself while recording.
    pub recorded_ms: u64,
    /// Segments recorded in this session.
    pub segments: u32,
    /// Of those, how many are still being transcribed.
    pub pending: u32,
    /// The transcript once finished; empty before.
    pub text: String,
    /// Why the session failed, when the phase is `failed`.
    pub error: Option<String>,
    /// One sentence about the last action (copied, the microphone stopped).
    pub notice: Option<String>,
    /// Set when the speech model is missing and not downloading: why, as
    /// one sentence; the window offers [`Action::DownloadModel`].
    pub model_error: Option<String>,
    /// The speech model's download, while it runs.
    pub download: Option<Download>,
    /// Grows whenever the recording library gains an entry or an entry's
    /// summary is replaced, so the window knows to list it again.
    pub library_revision: u64,
    /// The input device actually opened for this session's latest segment,
    /// by name; `None` before the session's first Record.
    pub microphone: Option<String>,
    /// The terms the last Copy learned from the user's corrections
    /// ([`crate::learn`]), until Undo, New, Discard or relaunch; empty when
    /// nothing was learned.
    pub learned: Vec<String>,
    /// The heard segments' raw Whisper text so far, joined in recording
    /// order; empty for a new session. Cleanup, glyphs and learned spellings
    /// apply only at finish.
    pub partial: String,
    /// Finished only: Whisper's joined transcript before cleanup, glyphs and
    /// learned spellings; `None` before finish and after a relaunch.
    pub raw_text: Option<String>,
    /// True exactly while the phase is `transcribing` and the local-AI
    /// cleanup pass is outstanding; false in every other state.
    pub post_processing: bool,
    /// What the last edit of a library entry, or the last redo of one
    /// ([`Action::CleanEntry`], [`Action::TranscribeEntry`]), did or is
    /// doing; `None` until there is one. It lives in memory only.
    pub entry_status: Option<EntryStatus>,
    /// The changes [`Action::ShowChanges`] asked for, kept up to date as
    /// the text they compare changes; `None` when none are asked for.
    pub changes: Option<Changes>,
    /// The vocabulary editor's lists while [`Action::OpenVocabulary`] has it
    /// open; `None` when it is closed. It lives in memory only.
    pub vocabulary_view: Option<VocabularyView>,
    /// Whether the session is a meeting ([`Action::RecordMeeting`]): the
    /// microphone and the system audio, transcribed as labelled turns.
    pub meeting: bool,
    /// While a meeting records or pauses: why the others' voices (the system
    /// audio) are not being captured; `None` when they are, and outside a
    /// meeting.
    pub others_error: Option<String>,
    /// The library entry the finished session was kept as; `None` before it
    /// finishes, when it heard nothing, and with the library off.
    pub archived: Option<String>,
}

/// The two word lists, as the vocabulary editor shows them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VocabularyView {
    /// The glossary file's terms, in file order, as the transcriber reads
    /// them ([`crate::vocabulary::terms`]); empty when the file is missing,
    /// unreadable or not UTF-8.
    pub vocabulary: Vec<VocabularyTerm>,
    /// The learned list's terms, newest first; empty when it is missing,
    /// unreadable or not UTF-8.
    pub learned: Vec<String>,
}

/// One glossary term: a line `TERM`, or `TERM (spoken: WORDS)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VocabularyTerm {
    /// The spelling to write.
    pub term: String,
    /// How the speaker says it, when the line gives a spoken form.
    pub spoken: Option<String>,
}

/// Which word list a term edit is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TermList {
    /// The glossary file ([`crate::store::vocabulary_path`]).
    Vocabulary,
    /// The learned list ([`crate::store::learned_path`]).
    Learned,
}

impl fmt::Display for TermList {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Vocabulary => "vocabulary",
            Self::Learned => "learned vocabulary",
        })
    }
}

/// [`Action::AddTerm`]'s text: which list, the term as typed and, for the
/// glossary, how it is said (`""` for none).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TermAdd {
    /// The list to add it to.
    pub list: TermList,
    /// The term, as typed.
    pub term: String,
    /// Its spoken form, as typed; `""` for none, and always `""` for the
    /// learned list.
    pub spoken: String,
}

/// [`Action::RemoveTerm`]'s text: which list, and the term as the editor
/// lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TermRemove {
    /// The list to remove it from.
    pub list: TermList,
    /// The term (for the glossary, its written form).
    pub term: String,
}

/// What an edit or a redo did, or is doing, to one library entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EntryStatus {
    /// The entry's id.
    pub id: String,
    /// Whether it is still running, finished or failed.
    pub state: EntryState,
    /// One sentence for the entry's status row.
    pub text: String,
}

/// Where an edit or a redo of a library entry is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EntryState {
    /// The redo's job is running; another redo is refused until it ends.
    Working,
    /// It finished: the text says what changed and what was learned.
    Done,
    /// It failed and changed nothing: the text says why.
    Failed,
}

/// The word-level changes from Whisper's text to the transcript.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Changes {
    /// The library entry's id, or `session` for the finished session.
    pub id: String,
    /// The words in order, each run with its kind; joined, the kept and
    /// inserted runs give the transcript.
    pub parts: Vec<Change>,
}

/// One run of words in [`Changes`], with the whitespace after each word.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Change {
    /// Kept, inserted or deleted.
    pub kind: ChangeKind,
    /// The run's text.
    pub text: String,
}

/// Whether a run of words was kept, inserted or deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ChangeKind {
    /// In both texts.
    Same,
    /// Only in the transcript.
    Inserted,
    /// Only in Whisper's text.
    Deleted,
}

/// How far the speech model's download has got.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Download {
    /// Bytes received so far.
    pub received_bytes: u64,
    /// The model's size in bytes.
    pub total_bytes: u64,
}

/// One recording in the library, as the window lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LibraryEntry {
    /// The entry's folder name: its session's start, `20261026-140309`,
    /// with `-2`, `-3` and so on after a collision.
    pub id: String,
    /// Its session's start in local time: `2026-10-26 14:03:09`.
    pub title: String,
    /// One sentence: the local model's summary, or an excerpt of the
    /// transcript.
    pub summary: String,
    /// The file in its folder that holds its audio: `audio.wav` until it is
    /// encoded (and for good when encoding fails), then `audio.m4a`; `None`
    /// when it keeps neither.
    pub audio: Option<String>,
    /// Whether its folder keeps `transcript.raw.txt`, Whisper's text from
    /// before cleanup, an edit or the learned spellings changed it.
    pub raw: bool,
    /// A dictation or a meeting (entry.json's `kind`; an entry from before
    /// meetings existed is a dictation).
    pub kind: EntryKind,
    /// A meeting's notes (`notes.md`, Markdown); `None` for a dictation and
    /// until the notes are written.
    pub notes: Option<String>,
}

/// What a library entry recorded.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EntryKind {
    /// One person dictating: the microphone alone.
    #[default]
    Dictation,
    /// A meeting: the microphone and the system audio, as labelled turns.
    Meeting,
}

/// [`Action::EditEntry`]'s text: which entry, and its transcript as the user
/// edited it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EntryEdit {
    /// The entry's id.
    pub id: String,
    /// The whole transcript, as edited.
    pub text: String,
}

/// [`Action::RenameEntry`]'s text: which entry, and the name the user gave
/// it (it replaces the entry's summary).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EntryRename {
    /// The entry's id.
    pub id: String,
    /// The new name, as typed.
    pub name: String,
}

/// [`Action::ExportEntry`]'s text: which entry, and the absolute path of the
/// `.md` file to write it to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EntryExport {
    /// The entry's id.
    pub id: String,
    /// Where the Markdown goes: an absolute path ending in `.md`.
    pub path: String,
}

/// Which model the optional cleanup pass asks ([`Settings::cleanup_backend`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CleanupBackend {
    /// The local Ollama server and its cleanup model (the default).
    #[default]
    Ollama,
    /// Sonnet through the user's `claude` CLI: the only setting that sends
    /// text off the Mac (each transcript goes to Anthropic).
    Claude,
}

/// The user's settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "a flat bag of independent settings, mirrored by the JSON shape"
)]
pub struct Settings {
    /// Whether new library entries are summarized by the local model.
    pub summaries: bool,
    /// Whether the window shows the library drawer.
    pub library_open: bool,
    /// The glossary file's absolute path, or `""` for the default
    /// (`vocabulary.txt` in the data folder). Over the bridge the engine
    /// always answers an absolute path.
    pub vocabulary: String,
    /// Whether each finished transcript is cleaned up by the local model
    /// ([`crate::cleanup`]).
    pub cleanup: bool,
    /// The Ollama model for summaries, or `""` for the engine's default.
    /// Over the bridge the engine always answers a model name.
    pub summary_model: String,
    /// The Ollama model for the cleanup pass, or `""` for the engine's
    /// default. Over the bridge the engine always answers a model name.
    pub cleanup_model: String,
    /// The library drawer's width in pixels, 110 to 440 (default 220). Read
    /// leniently from disk; see [`crate::settings`].
    pub library_width: u64,
    /// The input device to record from, by name, or `""` for the Mac's
    /// default input device. Stored and answered verbatim.
    pub input_device: String,
    /// Close the running segment after this many milliseconds of silence while recording; 0 is off. Read leniently from disk and read at each Record and Resume; see [`crate::settings`].
    pub silence_split_ms: u64,
    /// A hidden setting (no UI; edited in settings.json): when true, a finished recording also keeps each part's exact WAV in its library entry. Read leniently from disk; see [`crate::settings`].
    pub keep_segments: bool,
    /// The learned list's absolute path, or `""` for the default
    /// (`learned.txt` in the data folder). Over the bridge the engine
    /// always answers an absolute path.
    pub learned_vocabulary: String,
    /// The folder that holds the speech model, or `""` for the default
    /// (`models` in the data folder). Over the bridge the engine always
    /// answers an absolute path.
    pub model_folder: String,
    /// The global shortcut that starts and finishes a dictation, in Scriber's
    /// canonical form (`Opt+Cmd+D`); the core answers the default when the
    /// stored value cannot be parsed (see [`crate::menubar`]).
    pub toggle_shortcut: String,
    /// The global shortcut that pauses and resumes a dictation, in Scriber's
    /// canonical form (`Opt+Cmd+P`, ⌥⌘P); `""` means no second shortcut is
    /// registered. The core answers the fallback when the stored value cannot
    /// be used (see [`crate::menubar`]).
    pub pause_shortcut: String,
    /// Whether the menu bar plays the system's soft sound once the finished transcript lands on the clipboard; on by default. Read leniently from disk and read by [`crate::menubar::sound`]; the shell caches it.
    pub copy_sound: bool,
    /// Library entries older than this many days (by their title, the
    /// session's local start) go to the Trash automatically, at launch and
    /// after each new entry; 0 (the default, also when a client leaves it
    /// out) is off. Read leniently from disk: only 30, 90 and 365 are kept
    /// ([`crate::settings::TRASH_AFTER_DAYS`]).
    #[serde(default)]
    pub trash_after_days: u64,
    /// Whether a dictation finished from the global shortcut or the menu bar
    /// is pasted into the app the user was using (a posted ⌘V, after the
    /// copy); off by default, also when a client leaves it out. Read
    /// leniently from disk and read by [`crate::menubar::should_paste`].
    #[serde(default)]
    pub paste_into_app: bool,
    /// Read-only: whether macOS lets Scriber post the paste keystroke (the
    /// Accessibility permission), as the engine found it when it answered.
    /// Never saved; `false` from [`crate::settings::load`] and when a client
    /// leaves it out.
    #[serde(default)]
    pub paste_permission: bool,
    /// Which model cleans up each transcript when [`Self::cleanup`] is on:
    /// the local Ollama server (the default, also when a client leaves it
    /// out) or Claude through the `claude` CLI. Read leniently from disk:
    /// only `"claude"` chooses Claude, so nobody is ever moved to it.
    #[serde(default)]
    pub cleanup_backend: CleanupBackend,
    /// Whether the user acknowledged the consent notice shown the first time
    /// they record a meeting. Read leniently from disk: only the JSON boolean
    /// true counts; written only when true.
    #[serde(default)]
    pub meeting_consent: bool,
}

/// The input devices the microphone menu offers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InputDevices {
    /// The system's default input device, by name; `None` when there is
    /// none.
    pub default_device: Option<String>,
    /// Every other input device's name, sorted case-insensitively.
    pub others: Vec<String>,
}

impl InputDevices {
    /// The default device and every device's `names`: an empty default is
    /// none; `others` leaves out empty names and the default's, is sorted
    /// case-insensitively (ties by byte order) and holds each name once.
    #[must_use]
    pub fn new(default_device: Option<String>, names: impl IntoIterator<Item = String>) -> Self {
        let default_device = default_device.filter(|name| !name.is_empty());
        let mut others: Vec<String> = names
            .into_iter()
            .filter(|name| !name.is_empty() && Some(name) != default_device.as_ref())
            .collect();
        others.sort_by(|a, b| {
            a.to_lowercase()
                .cmp(&b.to_lowercase())
                .then_with(|| a.cmp(b))
        });
        others.dedup();
        Self {
            default_device,
            others,
        }
    }
}
