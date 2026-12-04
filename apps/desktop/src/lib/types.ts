// The bridge contract's JSON shapes (docs/design.md). The Rust side is
// crates/scriber-core/src/model.rs; crates/scriber-core/tests/fixtures/bridge-shapes.json
// holds one example of each, checked against both sides.

export type Phase = 'idle' | 'ready' | 'recording' | 'paused' | 'transcribing' | 'finished' | 'failed';

export type Action = 'new' | 'record' | 'pause' | 'resume' | 'done' | 'discard' | 'retry' | 'copy' | 'accept' | 'downloadModel' | 'undoLearn' | 'deleteEntry' | 'deleteEntries' | 'undoDelete' | 'finishDelete' | 'showEntry' | 'renameEntry' | 'exportEntry' | 'revealEntry' | 'editEntry' | 'cleanEntry' | 'transcribeEntry' | 'showChanges' | 'openVocabulary' | 'closeVocabulary' | 'addTerm' | 'removeTerm' | 'promoteTerm' | 'openAccessibility' | 'recordMeeting' | 'writeNotes' | 'copyNotes' | 'openAudioCapture';

/** How far the speech model's download has got. */
export interface Download {
  receivedBytes: number;
  totalBytes: number;
}

export interface Snapshot {
  /** Grows with every change; the window keeps the highest it has seen. */
  revision: number;
  phase: Phase;
  /** Milliseconds of audio in the closed segments; the window adds the running one. */
  recordedMs: number;
  /** Segments recorded in this session. */
  segments: number;
  /** Of those, how many are still being transcribed. */
  pending: number;
  /** The transcript once finished; empty before. */
  text: string;
  /** Why the session failed, when the phase is `failed`. */
  error: string | null;
  /** One sentence about the last action. */
  notice: string | null;
  /** Set when the speech model is missing and not downloading; the window offers `downloadModel`. */
  modelError: string | null;
  /** The speech model's download, while it runs. */
  download: Download | null;
  /** Grows whenever the recording library gains an entry or a summary; the window lists it again. */
  libraryRevision: number;
  /** The input device opened for this session's latest segment, by name; null before the first Record. */
  microphone: string | null;
  /** The terms the last Copy learned from the user's corrections, until Undo, New, Discard or relaunch; [] when none. */
  learned: string[];
  /** The heard segments' raw Whisper text so far, joined in recording order; '' for a new session. */
  partial: string;
  /** Finished only: Whisper's joined transcript before cleanup, glyphs and learned spellings; null before finish and after a relaunch. */
  rawText: string | null;
  /** True exactly while phase is 'transcribing' and the local-AI cleanup pass is outstanding; false in every other state. */
  postProcessing: boolean;
  /** What the last edit or redo of a library entry did or is doing; null until there is one (memory only). */
  entryStatus: EntryStatus | null;
  /** The changes `showChanges` asked for, kept up to date as the texts change; null when none are asked for. */
  changes: Changes | null;
  /** The vocabulary editor's two lists while `openVocabulary` has it open, read again after every action; null when closed (memory only). */
  vocabularyView: VocabularyView | null;
  /** Whether the session is a meeting (`recordMeeting`): the microphone and the Mac's system audio, transcribed as "You:" / "Others:" turns. */
  meeting: boolean;
  /** In a meeting: why the others' voices (the system audio) are not, or were not, being captured; null when they are, and outside a meeting. */
  othersError: string | null;
  /** The library entry the finished session was kept as; null before it finishes, when it heard nothing, and with the library off. */
  archived: string | null;
}

/** The glossary's terms in file order and the learned list's, newest first, as the vocabulary editor shows them. */
export interface VocabularyView {
  vocabulary: VocabularyTerm[];
  learned: string[];
}

/** One glossary term: a line `TERM`, or `TERM (spoken: WORDS)`. */
export interface VocabularyTerm {
  term: string;
  /** How the speaker says it, when the line gives a spoken form. */
  spoken: string | null;
}

/** Which word list a term edit is for: the glossary file or the learned list. */
export type TermList = 'vocabulary' | 'learned';

/** `addTerm`'s text, as JSON: the list, the term as typed and its spoken form ('' for none, always '' for the learned list). */
export interface TermAdd {
  list: TermList;
  term: string;
  spoken: string;
}

/** `removeTerm`'s text, as JSON: the list and the term as the editor lists it. */
export interface TermRemove {
  list: TermList;
  term: string;
}

/** What an edit or a redo (`cleanEntry`, `transcribeEntry`) did, or is doing, to one library entry. */
export interface EntryStatus {
  id: string;
  /** `working` while its job runs (another redo is refused), then `done` or `failed` (nothing changed). */
  state: 'working' | 'done' | 'failed';
  /** One sentence for the entry's status row. */
  text: string;
}

/** The word-level changes from Whisper's text to the transcript of an entry (its id) or the finished session (`session`). */
export interface Changes {
  id: string;
  parts: Change[];
}

/** One run of words, with the whitespace after each: kept, inserted (only in the transcript) or deleted (only in Whisper's text). */
export interface Change {
  kind: 'same' | 'inserted' | 'deleted';
  text: string;
}

/** One recording in the library, as the drawer lists it. */
export interface LibraryEntry {
  /** The entry's folder name: its start, `20261026-140309`, with `-2` and so on after a collision. */
  id: string;
  /** Its start in local time: `2026-10-26 14:03:09`. */
  title: string;
  /** One sentence: the local model's summary, or an excerpt of the transcript. */
  summary: string;
  /** The file in its folder that holds its audio: `audio.wav` until encoded (or when encoding failed), then `audio.m4a`; null when it keeps neither. */
  audio: string | null;
  /** Whether its folder keeps transcript.raw.txt, Whisper's text from before cleanup, an edit or the learned spellings changed it. */
  raw: boolean;
  /** A dictation or a meeting (entry.json's `kind`; an entry from before meetings is a dictation). */
  kind: EntryKind;
  /** A meeting's notes (notes.md, Markdown with Summary, Decisions, Action items and Open questions); null for a dictation and until they are written. */
  notes: string | null;
}

/** What a library entry recorded: one person dictating, or a meeting. */
export type EntryKind = 'dictation' | 'meeting';

/** `editEntry`'s text, as JSON: which entry, and its whole transcript as the user edited it. */
export interface EntryEdit {
  id: string;
  text: string;
}

/** `renameEntry`'s text, as JSON: which entry, and the name the user gave it (it replaces the summary). */
export interface EntryRename {
  id: string;
  name: string;
}

/** `exportEntry`'s text, as JSON: which entry, and the absolute path of the `.md` file to write. */
export interface EntryExport {
  id: string;
  path: string;
}

/** Which model cleans up each transcript: the local Ollama server (the default) or Claude through the claude CLI. */
export type CleanupBackend = 'ollama' | 'claude';

/** The user's settings. */
export interface Settings {
  /** Whether new recordings are summarized by the local model (Ollama). */
  summaries: boolean;
  /** Whether the library drawer is open. */
  libraryOpen: boolean;
  /** The glossary file's absolute path; send '' when it is not known yet (the saved one is kept). */
  vocabulary: string;
  /** Whether each transcript is cleaned up by the local model (Ollama). */
  cleanup: boolean;
  /** The Ollama model for summaries. */
  summaryModel: string;
  /** The Ollama model for post-processing. */
  cleanupModel: string;
  /** The library drawer's width in px, a whole number from 110 to 440 (a fraction is refused by the bridge). */
  libraryWidth: number;
  /** The input device to record from, by name; '' means the Mac default. Saved and answered verbatim. */
  inputDevice: string;
  /** Close the running part after this many ms of silence while recording; 0 is off (the window offers 0, 1500, 2500, 4000). */
  silenceSplitMs: number;
  /** A hidden setting: no UI, set by editing settings.json. Keeps each part's exact WAV in the library entry. */
  keepSegments: boolean;
  /** The learned list's absolute path; send '' when it is not known yet (the saved one is kept). */
  learnedVocabulary: string;
  /** The speech model's folder, absolute; send '' when it is not known yet (the saved one is kept), and the engine answers the default `<data folder>/models`. */
  modelFolder: string;
  /** The global shortcut that starts and finishes a dictation, in Scriber's form (`Opt+Cmd+D`); the engine answers the default when the stored value cannot be used. */
  toggleShortcut: string;
  /** The global shortcut that pauses and resumes a dictation, in Scriber's form (`Opt+Cmd+P`); '' when no second shortcut is registered, and the engine answers the fallback when the stored value cannot be used. */
  pauseShortcut: string;
  /** Whether the menu bar plays the system's soft Pop once the finished transcript lands on the clipboard. */
  copySound: boolean;
  /** Move recordings older than this many days to the Trash automatically (at launch and after each new one); 0 is off. The core keeps only 0, 30, 90 and 365. */
  trashAfterDays: number;
  /** Whether a dictation finished from the global shortcut or the menu bar is pasted into the app the user was using (⌘V after the copy); off by default. */
  pasteIntoApp: boolean;
  /** Read-only: whether macOS lets Scriber post the paste keystroke (Accessibility), as the engine found it when it answered; never saved. */
  pastePermission: boolean;
  /** Which model post-processing asks: 'ollama' (the default; the core reads anything but "claude" as it) or 'claude', the only setting that sends transcripts off the Mac. */
  cleanupBackend: CleanupBackend;
  /** Whether the user acknowledged the consent notice shown before the first meeting; false by default, saved only when true. */
  meetingConsent: boolean;
}

/** The input devices the microphone menu offers. */
export interface InputDevices {
  /** The Mac's default input device, by name; null when there is none. */
  defaultDevice: string | null;
  /** Every other input device's name, sorted case-insensitively. */
  others: string[];
}

/** The recordings the window asks about before they go to the Trash: their ids, and the words that name the one when there is one. */
export interface DeleteTarget {
  ids: string[];
  label: string;
}
