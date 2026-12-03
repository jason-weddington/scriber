// A deterministic stand-in for the Rust core, used whenever the frontend runs
// outside Tauri (Playwright, a plain browser). It runs the core's dictation
// state machine (crates/scriber-core/src/dictation.rs) over a fake microphone
// and a fake transcriber, and tests/unit/mock.spec.ts holds it to the core:
// same JSON shapes as the Rust fixture, same legal actions, same sentences.
//
// The page URL picks the scenario:
//   ?model=download       the speech model is missing: it downloads at launch, in 4 steps
//   ?model=fail           the same, but the first download fails half way (Retry download succeeds)
//   ?mic=silent           every segment is silence
//   ?transcribe=fail      each segment's first transcription fails (Retry succeeds)
//   ?clipboard=fail       the clipboard cannot be written
//   ?leftover=<n>         launch finds n segments of an unfinished session
//   ?long=1               each segment is heard as a long paragraph
//   ?fail=<call>          that call rejects: "dictation_state", "app_version", an action,
//                         "library_list", "library_get", "library_copy", "settings_get", "settings_set",
//                         "window_fullscreen", "pick_vocabulary_file", "pick_model_folder" or "library_audio" (where the
//                         webview reads an entry's audio) (with "Mock failure: <call>"); ?fail=vocabulary_open
//                         and ?fail=learned_vocabulary_open reject with the engine's
//                         "Could not open the vocabulary file: no text editor."
//   ?fullscreen=1         the window starts in full screen
//   ?pick=<path>          the open panel picks that file (default /mock/Documents/terms.txt);
//                         ?pick=cancel cancels it
//   ?hold=<call>          that call is held from launch (see hold below)
//   ?library=<n>          the recording library starts with n entries (see preloaded)
//   ?audio=none           those entries keep no audio (their `audio` is null, so the player is disabled)
//   ?audio=broken         every entry's audio is BROKEN_AUDIO, which the player cannot play
//   ?summaries=off        summaries start off in the settings
//   ?libraryOpen=0        the library drawer starts closed in the settings
//   ?libraryWidth=<n>   the drawer starts at that width in the settings
//   ?ollama=down          the summarizer fails, so each entry keeps its excerpt, and ollama_models
//                         rejects with "Local AI needs Ollama: connection refused."
//   ?summaryModel=<name>  the summary model starts as that name in the settings (else '', the default)
//   ?cleanupModel=<name>  the post-processing model starts as that name in the settings (else '')
//   ?cleanup=on           post-processing with the local model starts on in the settings
//   ?cleanupBackend=claude post-processing asks Claude (else the local model; the core reads nothing else as Claude)
//   ?inputs=many          input_devices answers MOCK_DEFAULT_INPUT and 30 others, Microphone 01 to Microphone 30
//   ?inputs=long          input_devices answers MOCK_DEFAULT_INPUT and one other with an 80-character name
//   ?inputs=none          input_devices answers no default and no others (Record then fails)
//   ?inputDevice=<name>   the saved input device starts as that name (else '', the Mac default)
//   ?silenceSplitMs=<n>   the silence split starts as n ms in the settings (else 0, off)
//   ?keepSegments=1       the hidden keep_segments setting starts true (else false)
//   ?copySound=off        the menu bar's copy sound starts off (else it is on)
//   ?pasteIntoApp=on      pasting into the app the user was using starts on (else it is off)
//   ?pastePermission=granted   macOS lets Scriber paste (Accessibility); else it does not, like a fresh install.
//                         settings_get answers it as pastePermission; turning the paste on while it is not
//                         granted asks macOS once (counted in pasteRequests), like Engine::set_settings
//   openAccessibility     legal in every phase, one revision bump; opens ACCESSIBILITY_PANE (kept in `panes`)
//   openAudioCapture      the same, opening AUDIO_CAPTURE_PANE
//   recordMeeting         Record from ready with a fake second track (crates/scriber-core/src/meeting.rs): each
//                         closed part is two parts, yours (heard) and the others' (othersHeard), merged into
//                         "You: …" / "Others: …" turns; never cleaned up or copied; archived with kind "meeting",
//                         then its notes (MOCK_NOTES) are written as a redo once 'notes' is not held.
//                         writeNotes and copyNotes answer like the core; cleanEntry and transcribeEntry refuse a
//                         meeting with MEETING_ENTRY.
//   ?others=fail          the system audio will not start: othersError says so and only you are heard
//   ?others=silent        the system audio delivers only zeros: once finished, othersError is OTHERS_SILENT
//   ?notes=fail           every notes job fails with notesFailed(NOTES_REASON)
//   ?meetingConsent=1     the meeting consent starts acknowledged in the settings
//   ?learnedVocabulary=<path>  the learned list starts at that absolute path (else DEFAULT_LEARNED_VOCABULARY)
//   ?modelFolder=<path>   the model folder starts at that absolute path (else DEFAULT_MODEL_FOLDER)
//   ?toggleShortcut=<value>   the toggle shortcut starts as that Scriber form (else DEFAULT_TOGGLE_SHORTCUT)
//   ?pauseShortcut=<value>   the pause shortcut starts as that Scriber form (else DEFAULT_PAUSE_SHORTCUT), answered by the read rule storedPauseShortcut
//   ?picked=<path>        the model folder panel picks that folder (default /mock/Models); ?picked=cancel cancels it
//   ?save=<path>          Export…'s save panel answers that path (default /mock/Documents/<suggested name>);
//                         ?save=cancel cancels it
//   ?trashAfterDays=<n>   the automatic clearing starts at n days in the settings (the read rule keeps 30, 90
//                         and 365; anything else is 0, off); it runs at launch against Date.now()
//   ?refuseMove=<id>      moving entry <id> out of the library fails with MOVE_REFUSED, so a delete of
//                         several moves the rest ("Moved N of M to the Trash: …")
//   ?raw=1                the preloaded entries keep Whisper's text (rawOf: lower case, no final period), so
//                         they list with raw true and Show changes has something to show
//   ?redo=fail            every redo's job fails: a transcription with REDO_FAILED, a cleanup with REDO_CLEANUP_FAILED
//   ?terms=some           the glossary starts as SOME_VOCABULARY (comments, a blank line, a spoken form) and the
//                         learned list as SOME_LEARNED; ?terms=many starts each with 40 terms (Term 01…, learned 01…)
//   ?termSave=fail        every vocabulary editor write fails with the core's "Could not save the <list>: read-only volume"
// The vocabulary editor (openVocabulary, closeVocabulary, addTerm, removeTerm, promoteTerm) answers like the
// core (crates/scriber-core/src/dictation/vocab.rs and vocabulary_edit.rs, ported in mock-terms.ts): legal in
// every phase, one revision bump, the same checks and sentences; the glossary is kept as text, so an edit
// changes only its own line, and the learned list is the one learning uses. While open, the snapshot's
// vocabularyView lists both. Learning leaves out terms spelled exactly as a glossary line, like the core.
// Editing and redoing entries (editEntry, cleanEntry, transcribeEntry) and showChanges answer like the
// core (crates/scriber-core/src/dictation/redo.rs): the same refusals, sentences, entryStatus and bumps.
// An edit keeps the text before it as the entry's raw text (when it keeps none), learns like Copy (into
// the learned list only: the session's learned terms and Undo are its own) and refreshes an excerpt
// summary. A redo's transcription waits on the 'transcribe' hold and hears HEARD_AGAIN; its cleanup waits
// on 'cleanup' and answers its text unchanged; with cleanup on a transcription goes on to a cleanup. diff
// ports the core's diff::diff exactly, and the changes follow every action and redo like the core's.
// Deleting holds entries for Undo like the core (deleteEntry, deleteEntries, undoDelete, finishDelete:
// the same checks, sentences and bumps); each held entry that goes on to the Trash appends its folder
// (library-trash/<id>) to window.__mockBridge.trashed. showEntry keeps the shown id, which the automatic
// clearing (at launch and after each archive, by the core's expired rule) never moves.
// Export… appends each save panel's suggested name to window.__mockBridge.exportPanels and each file
// the core would write ({ path, markdown }) to window.__mockBridge.exported; Reveal in Finder appends the
// folder the core would show (library/<id>) to window.__mockBridge.revealed. renameEntry, exportEntry and
// revealEntry answer like the core (legal in every phase; the same sentences; a rename bumps the library
// and keeps the name from a later summary); library_list(query) filters like the core's library::search.
// The mock's encoder always fails, as afconvert does on every host but a Mac: each entry keeps audio.wav
// and no encode bumps the library revision. Its audio is MOCK_AUDIO_MS of a quiet tone, as a WAV data
// URL (libraryAudio), so Chromium can play, pause and seek it with no file and no asset protocol.
// window.__mockBridge.split() is the fake microphone closing the running part at a silence: with the
// split read at the last Record or Resume non-zero and the session recording, it closes the part
// (queued for transcription like a Pause) while recording goes on; otherwise it does nothing.
// `pick_vocabulary_file` and `pick_model_folder` are gated the same way, so `?hold=pick_vocabulary_file` / `?hold=pick_model_folder` work though the list above does not name either picker.
// A test can hold a call so the UI is seen mid-call, and release it:
//   window.__mockBridge.hold('dictation_act' | 'transcribe' | 'download' | 'summarize' | 'cleanup' | 'notes' | 'ollama_models' | 'input_devices' | 'window_fullscreen') ... release(...)
// window.__mockBridge.setFullscreen(on) changes the full-screen state and tells the listeners.
// window.__mockBridge.menuRecord() is the menu bar's Record (or the global toggle), from outside the window.
// window.__mockBridge.setInputs(others) replaces the other input devices for later listings and Records.
// window.__mockBridge.setFailing(name) makes a call fail from then on, as ?fail=<name> does from launch.
// input_devices counts its calls in window.__mockBridge.inputListings. Record and Resume open the
// saved input device like the core: '' opens the default; a saved name that is the default or
// listed opens it; any other falls back to the default with the core's input_fallback notice; with
// no default they reject with "Could not start recording: there is no input device". The snapshot's
// microphone names what opened, and New and Discard clear it.
// ('download' holds each step of the model's download; 'summarize' holds
// each new library entry's summary; 'cleanup' holds the cleanup pass over a
// finished transcript, with cleanup on, which keeps the session
// transcribing, and reads as postProcessing true; the mock cleaner answers the transcript unchanged.) A finished session with a transcript is
// archived into the library like the core does it (crates/scriber-core/src/library.rs). While recording the
// mock emits a synthetic input level every LEVEL_MS, like the core's 50 ms
// windows; while a meeting records it also emits the system audio's level
// (onOthersLevel, the core's Event::OthersLevel) on the same beat:
// syntheticOthersLevel, 0 under ?others=silent (the tap hears only zeros), and
// none under ?others=fail (the system audio never started). The settings' vocabulary is kept like the engine keeps it: '' for
// the default (answered as MOCK_VOCABULARY), and settings_set's '' keeps the
// saved path while MOCK_VOCABULARY is saved as ''. The learned list is kept
// the same way, answered as DEFAULT_LEARNED_VOCABULARY, and the model folder
// the same way too, answered as DEFAULT_MODEL_FOLDER. Open in Text Editor appends
// the resolved path to window.__mockBridge.opened, and Browse… the path its
// open panel starts at to window.__mockBridge.browsed. The models are kept
// like the engine keeps them: '' for the default (answered as
// MOCK_DEFAULT_MODEL), settings_set's '' keeps the saved model and
// MOCK_DEFAULT_MODEL is saved as ''. ollama_models answers MOCK_MODELS
// ('ollama_models' holds it) and counts its calls in
// window.__mockBridge.modelListings. Segment durations and the level and download timers run on
// Date.now() and setTimeout, so Playwright's clock controls them.
// Learning (crates/scriber-core/src/learn.rs) is ported exactly below: learnCandidates, learnTerms,
// rememberTerms and enforceTerms. The mock keeps its learned list in memory (it starts empty, and the
// mock vocabulary is empty): Copy and Accept on a finished session learn the corrections into it and sets the
// snapshot's learned and an undo list like the core (no log); finish enforces the learned spellings;
// Accept learns the same way but writes no clipboard and sets no notice; undoLearn restores the list as it was before the last learning Copy or Accept; New and Discard clear learned.

import {
  clampLibraryWidth,
  DEFAULT_PAUSE_SHORTCUT,
  DEFAULT_TOGGLE_SHORTCUT,
  entryMarkdown,
  isShortcut,
  LIBRARY_WIDTH_DEFAULT,
  shortcutAria,
  SILENCE_SPLIT_MAX_MS,
  SILENCE_SPLIT_MIN_MS,
} from './format';
import { addLearned, addLine, checkTerm, glossaryEntries, glossaryTerms, removeLearned, removeLine, termSaveFailed } from './mock-terms';
import type { Action, Change, Changes, Download, EntryStatus, InputDevices, LibraryEntry, Phase, Settings, Snapshot, TermList, VocabularyView } from './types';

/** A mock library entry: what the list shows, its transcript and Whisper's text (raw, when kept); `named` once renamed, `excerpt` while its summary is one. */
type MockEntry = LibraryEntry & { transcript: string; whisper: string | null; named?: boolean; excerpt?: boolean };

/** The version the mock reports, so a mock can never pass for the real app. */
export const MOCK_VERSION = '0.0.0-mock';

/** The model's size, as the core pins it (crates/scriber-core/src/download.rs). */
export const MODEL_BYTES = 1_624_555_275;

/** How often the mock's level arrives while recording: the core's 50 ms window. */
export const LEVEL_MS = 50;

/** The mock download's steps, and the time each takes. */
export const DOWNLOAD_STEPS = 4;
export const DOWNLOAD_STEP_MS = 60;

/** Why the mock's first download fails under ?model=fail. */
export const DOWNLOAD_REASON = 'the connection was reset';

/** The core's sentences (crates/scriber-core/src/dictation.rs). */
export const COPIED = 'Copied to the clipboard.';
export const DOWNLOADING = 'The speech model is still downloading.';
export const NO_DOWNLOAD = 'The speech model is already installed or downloading.';
export const NOTHING_HEARD =
  'No speech was heard. If you spoke, check that Scriber may use the microphone in System Settings, Privacy & Security, Microphone.';

/** How the core names each action in a refusal (`impl Display for Action`). */
export const ACTION_NAMES: Readonly<Record<Action, string>> = {
  new: 'start a new session',
  record: 'record',
  pause: 'pause',
  resume: 'resume',
  done: 'finish',
  discard: 'discard',
  retry: 'retry',
  copy: 'copy',
  accept: 'accept',
  downloadModel: 'download the speech model',
  undoLearn: 'undo learning',
  deleteEntry: 'delete the recording',
  deleteEntries: 'delete the recordings',
  undoDelete: 'undo the move to the Trash',
  finishDelete: 'finish the move to the Trash',
  showEntry: 'show the recording',
  renameEntry: 'rename the recording',
  exportEntry: 'export the recording',
  revealEntry: 'show the recording in the Finder',
  editEntry: 'edit the recording',
  cleanEntry: 'clean up the recording again',
  transcribeEntry: 'transcribe the recording again',
  showChanges: 'show the changes',
  openVocabulary: 'open the vocabulary',
  closeVocabulary: 'close the vocabulary',
  addTerm: 'add the term',
  removeTerm: 'remove the term',
  promoteTerm: 'move the term to the vocabulary',
  openAccessibility: 'open System Settings',
  recordMeeting: 'record a meeting',
  writeNotes: 'write the notes',
  copyNotes: 'copy the notes',
  openAudioCapture: 'open System Settings',
};

/** The core's meeting sentences (crates/scriber-core/src/meeting.rs and dictation.rs). */
export const AUDIO_CAPTURE_PANE = 'x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture';
export const MEETING_SAVED = 'Meeting saved.';
export const SAVED_WRITING = 'Meeting saved. Writing the notes…';
export const WRITING_NOTES = 'Writing the meeting notes…';
export const NOTES_WRITTEN = 'Notes written.';
export const NOTES_LATER = 'Write its notes once the other recording is done.';
export const NOTES_NEED = 'Notes need the local AI (Ollama) or Claude; the transcript is saved.';
export const OTHERS_SILENT =
  "Others' voices were not captured: the system audio was silent the whole meeting. If you were on a call, let Scriber record system audio in System Settings.";
export const NOT_A_MEETING = 'Only a meeting has notes.';
export const NO_NOTES = 'This meeting has no notes yet.';
export const MEETING_ENTRY = 'A meeting keeps its transcript as it was heard: only a dictation is cleaned up or transcribed again.';
export const NO_MEETINGS = 'Meetings need the Scriber app on the Mac, which can hear other apps.';
/** The core's MEETING_SPLIT_MS: a meeting's silence split when the setting is off. */
export const MEETING_SPLIT_MS = 1000;
/** Why the system audio will not start under ?others=fail, and why notes fail under ?notes=fail. */
export const OTHERS_REASON = 'there is no output device';
export const NOTES_REASON = 'connection refused';
/** The notes the mock cleaner writes: the core's four sections, with bold runs, an HTML injection attempt (drawn as text) and enough lines to scroll. */
export const MOCK_NOTES =
  '## Summary\nA mock meeting about **the launch plan**. Nobody typed <img src=x onerror=alert(1)> on purpose.\n\n' +
  '## Decisions\n- Ship the beta on **Friday**.\n- Keep the old export.\n\n' +
  '## Action items\n- Priya: send the draft by Friday.\n- Sam: book the room.\n- You: write the release notes.\n\n' +
  '## Open questions\n- Who owns support?\n- Is the date firm?\n';

/** The core's others_not_captured and notes_failed. */
export function othersNotCaptured(why: string): string {
  return `Others' voices are not being captured: ${why}. Only your microphone is recording.`;
}
export function notesFailed(why: string): string {
  return `Could not write the notes: ${why}. ${NOTES_NEED}`;
}

/** What the mock's system audio hears in part `index`. */
export function othersHeard(index: number): string {
  return `This is what the others said in part ${String(index + 1)}.`;
}

/** One transcribed part of a meeting: its track, where it starts and its text (null when silent). */
export interface MeetingPart {
  track: 'You' | 'Others';
  startMs: number;
  text: string | null;
}

/** The core's meeting::transcript: parts by start (a tie goes to You), empty ones dropped, a track's consecutive parts one turn. */
export function meetingTranscript(parts: readonly MeetingPart[]): string {
  const sorted = [...parts].sort((a, b) => a.startMs - b.startMs || (a.track === b.track ? 0 : a.track === 'You' ? -1 : 1));
  const turns: { track: string; said: string }[] = [];
  for (const part of sorted) {
    const text = (part.text ?? '').trim();
    if (text === '') continue;
    const last = turns.at(-1);
    if (last?.track === part.track) last.said += ` ${text}`;
    else turns.push({ track: part.track, said: text });
  }
  return turns.map((t) => `${t.track}: ${t.said}`).join('\n\n');
}

/** The core's library::markdown: a meeting's notes go between the heading and a Transcript heading. */
export function meetingMarkdown(name: string, notes: string, transcript: string): string {
  return entryMarkdown(name, `${notes.trimEnd()}\n\n## Transcript\n\n${transcript}`);
}

/** The Accessibility pane of System Settings (menubar::ACCESSIBILITY_PANE). */
export const ACCESSIBILITY_PANE = 'x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility';

/** ?terms=some: a hand-edited glossary, and a learned list. */
export const SOME_VOCABULARY = '# Project names\n\nTauri\nSQL (spoken: sequel)\nScriber\n';
export const SOME_LEARNED = ['tightbeam', 'Vortac'];

/** Why every write fails under ?termSave=fail. */
export const TERM_SAVE_REASON = 'read-only volume';

/** The core's legal actions per phase. */
const LEGAL: Readonly<Record<Phase, readonly Action[]>> = {
  idle: ['new'],
  ready: ['record', 'discard'],
  recording: ['pause', 'done', 'discard'],
  paused: ['resume', 'done', 'discard'],
  transcribing: [],
  finished: ['new', 'discard', 'copy', 'accept', 'undoLearn'],
  failed: ['new', 'discard', 'retry'],
};

/** The core's NotInLibrary sentence (crates/scriber-engine/src/lib.rs). */
export const NOT_IN_LIBRARY = 'That recording is no longer in the library.';

/** The core's redo sentences (crates/scriber-core/src/dictation/redo.rs). */
export const SAVED = 'Saved.';
export const NO_EDIT = 'No changes to save.';
export const TRANSCRIBING_AGAIN = 'Transcribing this recording again…';
export const CLEANING_AGAIN = 'Cleaning up this recording with local AI…';
export const TRANSCRIBED_AGAIN = 'Transcribed again.';
export const CLEANED_AGAIN = 'Cleaned up again.';
export const CLEANUP_UNCHANGED = 'Cleanup changed nothing.';
export const ENTRY_BUSY = 'A recording is already being redone. Try again once it is finished.';
export const NO_AUDIO = 'This recording keeps no audio to transcribe.';
export const NO_RAW = 'There is no text from before cleanup to compare with.';

/** The core's transcribe_failed, clean_failed, cleanup_not_used and with_learned. */
export function transcribeFailed(why: string): string {
  return `Could not transcribe this recording again: ${why}.`;
}
export function cleanFailed(why: string): string {
  return `Could not clean up this recording again: ${why}.`;
}
export function cleanupNotUsed(why: string): string {
  return `Transcribed again, without the local AI's cleanup: ${why}.`;
}
export function withLearned(text: string, learned: readonly string[]): string {
  return learned.length === 0 ? text : `${text} Learned: ${learned.join(', ')}.`;
}

/** The core's Dictating refusal of a redo while recording, paused or transcribing. */
export function dictating(action: Action): string {
  return `Finish or discard the dictation first, then ${ACTION_NAMES[action]}.`;
}

/** What the mock transcriber hears when an entry is transcribed again. */
export const HEARD_AGAIN = 'This recording, heard again.';

/** Why a redo's job fails under ?redo=fail. */
export const REDO_FAILED = 'model exploded';
export const REDO_CLEANUP_FAILED = 'connection refused';

/** ?raw=1: Whisper's text for a preloaded transcript: lower case, without its final period. */
export function rawOf(transcript: string): string {
  return transcript.toLowerCase().replace(/\.$/, '');
}

/** The core's diff::MAX_CELLS. */
export const MAX_CELLS = 4_000_000;

interface Piece {
  word: string;
  text: string;
}

/** The core's diff::pieces: each word with the whitespace after it; leading whitespace dropped. */
function pieces(text: string): Piece[] {
  const out: Piece[] = [];
  for (const part of text.match(/\S+\s*|\s+/gu) ?? []) {
    const word = part.trimEnd();
    if (word === '') {
      const last = out.at(-1);
      if (last !== undefined) last.text += part;
    } else out.push({ word, text: part });
  }
  return out;
}

/** The core's diff::push: joins a run to the last one of its kind. */
function pushChange(out: Change[], kind: Change['kind'], text: string): void {
  const last = out.at(-1);
  if (last?.kind === kind) last.text += text;
  else out.push({ kind, text });
}

/** The core's diff::replaced. */
function replaced(gone: Piece[], came: Piece[], out: Change[]): void {
  let deleted = gone.map((p) => p.text).join('');
  if (deleted !== '') {
    if (out.length > 0 && !/\s$/u.test(out.at(-1)?.text ?? '')) deleted = ` ${deleted}`;
    if (came.length > 0 && !/\s$/u.test(deleted)) deleted += ' ';
    pushChange(out, 'deleted', deleted);
  }
  for (const piece of came) pushChange(out, 'inserted', piece.text);
}

/** The core's diff::middle. */
function middle(old: Piece[], next: Piece[], out: Change[]): void {
  if (old.length * next.length > MAX_CELLS) {
    replaced(old, next, out);
    return;
  }
  const table = Array.from({ length: old.length + 1 }, () => new Array<number>(next.length + 1).fill(0));
  const cell = (r: number, c: number): number => table[r]?.[c] ?? 0;
  for (let r = old.length - 1; r >= 0; r--) {
    for (let c = next.length - 1; c >= 0; c--) {
      const row = table[r];
      if (row !== undefined) row[c] = old[r]?.word === next[c]?.word ? cell(r + 1, c + 1) + 1 : Math.max(cell(r + 1, c), cell(r, c + 1));
    }
  }
  let gone: Piece[] = [];
  let came: Piece[] = [];
  let r = 0;
  let c = 0;
  for (let a = old[r], b = next[c]; a !== undefined && b !== undefined; a = old[r], b = next[c]) {
    if (a.word === b.word) {
      replaced(gone, came, out);
      gone = [];
      came = [];
      pushChange(out, 'same', b.text);
      r += 1;
      c += 1;
    } else if (cell(r + 1, c) >= cell(r, c + 1)) {
      gone.push(a);
      r += 1;
    } else {
      came.push(b);
      c += 1;
    }
  }
  replaced([...gone, ...old.slice(r)], [...came, ...next.slice(c)], out);
}

/** The core's diff::diff: the word-level changes from `from` to `to`. */
export function diff(from: string, to: string): Change[] {
  const old = pieces(from);
  const next = pieces(to);
  let prefix = 0;
  while (prefix < old.length && prefix < next.length && old[prefix]?.word === next[prefix]?.word) prefix += 1;
  const rest = Math.min(old.length, next.length) - prefix;
  let suffix = 0;
  while (suffix < rest && old[old.length - 1 - suffix]?.word === next[next.length - 1 - suffix]?.word) suffix += 1;
  const out: Change[] = [];
  for (const piece of next.slice(0, prefix)) pushChange(out, 'same', piece.text);
  middle(old.slice(prefix, old.length - suffix), next.slice(prefix, next.length - suffix), out);
  for (const piece of next.slice(next.length - suffix)) pushChange(out, 'same', piece.text);
  return out;
}

/** The core's NothingToUndo sentence (dictation.rs). */
export const NOTHING_TO_UNDO = 'There is nothing to undo.';

/** Why ?refuseMove=<id> refuses to move that entry out of the library. */
export const MOVE_REFUSED = 'the folder is in use';

/** The core's Trash sentence (dictation.rs). */
export function trashFailed(reason: string): string {
  return `Could not move the recording to the Trash: ${reason}`;
}

/** The core's PartlyTrashed sentence (dictation.rs). */
export function partlyTrashedText(moved: number, of: number, reason: string): string {
  return `Moved ${String(moved)} of ${String(of)} to the Trash: ${reason}.`;
}

/** The ages the core's read rule keeps for trash_after_days (settings.rs TRASH_AFTER_DAYS); anything else is 0. */
export function storedTrashAfter(days: number): number {
  return [30, 90, 365].includes(days) ? days : 0;
}

/**
 * The core's title_seconds (library.rs): `2026-10-26 14:03:09` as seconds on a
 * calendar without zones or daylight saving (only differences mean anything);
 * null unless it is exactly that shape with a real month, day and time.
 */
export function titleSeconds(t: string): number | null {
  const m = /^(\d{4})-(\d{2})-(\d{2}) (\d{2}):(\d{2}):(\d{2})$/.exec(t);
  if (m === null) return null;
  const [year, month, day, hour, minute, second] = m.slice(1).map(Number) as [number, number, number, number, number, number];
  if (month < 1 || month > 12 || day < 1 || day > 31 || hour > 23 || minute > 59 || second > 59) return null;
  const utc = new Date(0);
  utc.setUTCFullYear(year, month - 1, day);
  return utc.getTime() / 1000 + hour * 3600 + minute * 60 + second;
}

/** The core's expired (library.rs): the ids of `entries` whose title is more than `days` days before `now` (local time), in their order. */
export function expiredIds(entries: readonly LibraryEntry[], now: Date, days: number): string[] {
  const local = Date.UTC(now.getFullYear(), now.getMonth(), now.getDate(), now.getHours(), now.getMinutes(), now.getSeconds()) / 1000;
  const cutoff = local - days * 86_400;
  return entries.filter((e) => {
    const t = titleSeconds(e.title);
    return t !== null && t < cutoff;
  }).map((e) => e.id);
}

/** The core's EmptyName sentence (dictation.rs). */
export const EMPTY_NAME = 'A recording needs a name.';

/** The core's ExportPath sentence (dictation.rs). */
export const EXPORT_PATH = 'A recording is exported to a Markdown file (.md).';

/** The core's BadRequest sentence for `action` (dictation.rs). */
export function badRequest(action: Action): string {
  return `That request to ${ACTION_NAMES[action]} is not valid.`;
}

/** Where the mock save panel puts an export without ?save=. */
export const MOCK_SAVE_FOLDER = '/mock/Documents';

/** The default glossary's absolute path, as the engine answers it. */
export const MOCK_VOCABULARY = '/mock/data/vocabulary.txt';

/** The default learned list's absolute path, as the engine answers it. */
export const DEFAULT_LEARNED_VOCABULARY = '/mock/data/learned.txt';

/** The default speech-model folder, as the engine answers it. */
export const DEFAULT_MODEL_FOLDER = '/mock/data/models';

/** What the mock open panel picks without ?pick=. */
export const MOCK_PICK = '/mock/Documents/terms.txt';

/** The engine's sentence when the text editor cannot open the glossary. */
export const OPEN_FAILED = 'Could not open the vocabulary file: no text editor.';

/** The engine's default Ollama model (DEFAULT_SUMMARY_MODEL), as answered for an unset choice. */
export const MOCK_DEFAULT_MODEL = 'qwen3.8:27b-mlx';

/** The models the mock Ollama has installed, sorted. */
export const MOCK_MODELS: readonly string[] = ['gemma3:4b', 'qwen3.8:27b-mlx'];

/** Why ollama_models rejects under ?ollama=down. */
export const OLLAMA_DOWN = 'Local AI needs Ollama: connection refused.';

/** The mock Mac's default input device. */
export const MOCK_DEFAULT_INPUT = 'Jabra Evolve 65';

/** The mock Mac's other input devices, sorted. */
export const MOCK_INPUTS: readonly string[] = ['AirPods Pro', 'MacBook Pro Microphone'];

/** The core's notice when the chosen input device will not open (dictation.rs input_fallback). */
export function inputFallback(wanted: string, opened: string): string {
  return `${wanted} is not available, so this part is recording from the Mac default, ${opened}.`;
}

/** The core's refusal when no input device opens (the cpal adapter's sentence). */
export const NO_INPUT = 'Could not start recording: there is no input device';

/** How long every mock entry's audio is: a WAV of a quiet tone. */
export const MOCK_AUDIO_MS = 3000;

/** The mock WAV's sample rate: 8 kHz, 8-bit mono, so the data URL stays small. */
const MOCK_AUDIO_RATE = 8000;

/** MOCK_AUDIO_MS of a quiet 440 Hz tone as a WAV file (8 kHz, unsigned 8-bit, mono), as a data URL. */
export function mockAudio(): string {
  const n = (MOCK_AUDIO_RATE * MOCK_AUDIO_MS) / 1000;
  const bytes = new Uint8Array(44 + n);
  const view = new DataView(bytes.buffer);
  const text = (at: number, word: string): void => {
    for (let i = 0; i < word.length; i++) bytes[at + i] = word.charCodeAt(i);
  };
  text(0, 'RIFF');
  view.setUint32(4, 36 + n, true);
  text(8, 'WAVE');
  text(12, 'fmt ');
  view.setUint32(16, 16, true);
  view.setUint16(20, 1, true);
  view.setUint16(22, 1, true);
  view.setUint32(24, MOCK_AUDIO_RATE, true);
  view.setUint32(28, MOCK_AUDIO_RATE, true);
  view.setUint16(32, 1, true);
  view.setUint16(34, 8, true);
  text(36, 'data');
  view.setUint32(40, n, true);
  for (let i = 0; i < n; i++) bytes[44 + i] = 128 + Math.round(8 * Math.sin((2 * Math.PI * 440 * i) / MOCK_AUDIO_RATE));
  let binary = '';
  for (const b of bytes) binary += String.fromCharCode(b);
  return `data:audio/wav;base64,${btoa(binary)}`;
}

/** ?audio=broken's audio: a data URL that is no audio file, so the player reports it cannot play. */
export const BROKEN_AUDIO = 'data:audio/wav;base64,AAAA';

/** What the mock summarizer answers for every entry. */
export const MOCK_SUMMARY = 'A dictated note.';

/** The core's whitespace (`char::is_whitespace`): JavaScript's \s plus U+0085, without U+FEFF. */
function isSpace(c: string): boolean {
  return c !== '\uFEFF' && /[\s\u0085]/u.test(c);
}

/** Every whitespace run as one space, trimmed. */
function collapse(text: string): string {
  const words: string[] = [];
  let word = '';
  for (const c of Array.from(text)) {
    if (isSpace(c)) {
      if (word !== '') words.push(word);
      word = '';
    } else word += c;
  }
  if (word !== '') words.push(word);
  return words.join(' ');
}

/** The core's excerpt (library.rs): whole up to 30 characters, else cut and followed by "...". */
export function excerpt(text: string): string {
  const chars = Array.from(collapse(text));
  if (chars.length <= 30) return chars.join('');
  const head = chars.slice(0, 30);
  const space = head.lastIndexOf(' ');
  const kept = head.slice(0, space >= 20 ? space : 30);
  while (kept.length > 0 && (isSpace(kept.at(-1) ?? '') || ',;:-.'.includes(kept.at(-1) ?? ''))) kept.pop();
  return `${kept.join('')}...`;
}

/** The core's title (library.rs): `date` in local time as `YYYY-MM-DD HH:MM:SS`. */
export function title(date: Date): string {
  const two = (n: number): string => String(n).padStart(2, '0');
  const day = `${String(date.getFullYear()).padStart(4, '0')}-${two(date.getMonth() + 1)}-${two(date.getDate())}`;
  return `${day} ${two(date.getHours())}:${two(date.getMinutes())}:${two(date.getSeconds())}`;
}

/** The core's base_id: `2026-10-26 14:03:09` becomes `20261026-140309`. */
export function baseId(t: string): string {
  return t.replace(/[-:]/g, '').replace(' ', '-');
}

/** The core's list order: by base id, then by suffix (none counts as 1), newest first. */
function newestFirst(a: LibraryEntry, b: LibraryEntry): number {
  const key = (id: string): [string, number] => [id.slice(0, 15), Number(id.slice(16) || '1')];
  const [ab, an] = key(a.id);
  const [bb, bn] = key(b.id);
  return ab === bb ? bn - an : ab < bb ? 1 : -1;
}

/** Preloaded entry `k` (0-based, newest first): 2026-10-26 09:00:00 local, minus k minutes. */
export function preloaded(k: number): LibraryEntry & { transcript: string } {
  const t = title(new Date(new Date(2026, 9, 26, 9, 0, 0).getTime() - k * 60_000));
  return {
    id: baseId(t),
    title: t,
    summary: `Preloaded recording number ${String(k + 1)}.`,
    audio: 'audio.wav',
    raw: false,
    kind: 'dictation',
    notes: null,
    transcript: `This is preloaded recording number ${String(k + 1)}.`,
  };
}

export function refusal(action: Action, phase: Phase): string {
  return `Cannot ${ACTION_NAMES[action]} while ${phase}.`;
}

export function modelMissing(path: string): string {
  return `The speech model is missing from ${path}.`;
}

export function downloadFailed(reason: string): string {
  return `Could not download the speech model: ${reason}.`;
}

/** The mock system audio's level for its `n`th window: swells out of step with the microphone's, deterministic. */
export function syntheticOthersLevel(n: number): number {
  return Math.min(1, 0.08 + 0.7 * Math.abs(Math.cos(n * 0.31)) * (0.6 + 0.4 * Math.cos(n * 0.07)));
}

/** The mock microphone's level for its `n`th window: speech-like swells, deterministic. */
export function syntheticLevel(n: number): number {
  return Math.min(1, 0.1 + 0.75 * Math.abs(Math.sin(n * 0.45)) * (0.7 + 0.3 * Math.sin(n * 0.13)));
}

export function partFailed(part: number, total: number, reason: string): string {
  return `Part ${String(part)} of ${String(total)} could not be transcribed: ${reason}. Retry to try again.`;
}

export function leftover(n: number): string {
  return `The last session was not transcribed. Retry to transcribe its ${String(n)} recorded ${n === 1 ? 'part' : 'parts'}, or start a new session.`;
}

/** What the fake transcriber hears in segment `index`. */
export function heard(index: number, long: boolean): string {
  const short = `This is part ${String(index + 1)} of the dictation.`;
  return long ? Array.from({ length: 40 }, () => short).join(' ') : short;
}

/** The core's joining rule: each segment a paragraph, silent ones left out. */
export function join(texts: (string | null)[]): string {
  return texts.filter((t): t is string => t !== null).join('\n\n');
}

/** The width the core's `load` reads from `settings.json`: a non-negative integer clamped, else the default. */
export function storedWidth(n: number): number {
  return Number.isInteger(n) && n >= 0 ? clampLibraryWidth(n) : LIBRARY_WIDTH_DEFAULT;
}

/** The silence split the core's `load` reads from `settings.json`: 0, or a whole number of ms in range, else 0. */
export function storedSplit(n: number): number {
  return n === 0 || (Number.isInteger(n) && n >= SILENCE_SPLIT_MIN_MS && n <= SILENCE_SPLIT_MAX_MS) ? n : 0;
}

/** The core's read rule for the toggle shortcut (crates/scriber-core/src/settings.rs). */
export function storedShortcut(value: string): string {
  return isShortcut(value) ? value : DEFAULT_TOGGLE_SHORTCUT;
}

/** The core's read rule for the pause shortcut: kept when accepted and not the toggle's accelerator, else the default or ''. */
export function storedPauseShortcut(value: string, toggle: string): string {
  if (isShortcut(value) && shortcutAria(value) !== shortcutAria(toggle)) return value;
  return shortcutAria(DEFAULT_PAUSE_SHORTCUT) === shortcutAria(toggle) ? '' : DEFAULT_PAUSE_SHORTCUT;
}

/** The engine's write rule for a model: '' keeps the saved one, the default is saved as ''. */
function stored(sent: string, saved: string): string {
  if (sent === '') return saved;
  return sent === MOCK_DEFAULT_MODEL ? '' : sent;
}

/** The core's learn::MAX_RUN_WORDS, MAX_RUNS, MIN_FIX_CHARS and MAX_LEARNED. */
export const MAX_RUN_WORDS = 3;
export const MAX_RUNS = 5;
export const MIN_FIX_CHARS = 4;
export const MAX_LEARNED = 100;

/** The core's `char::is_alphanumeric`. */
function isAlnum(c: string): boolean {
  return /[\p{Alphabetic}\p{N}]/u.test(c);
}

/** The core's whitespace for splitting words. */
function isWhite(c: string): boolean {
  return /\p{White_Space}/u.test(c);
}

interface LearnWord {
  text: string;
  start: boolean;
}

/** The core's learn::words: stripped words and whether each starts a sentence. */
function learnWords(text: string): LearnWord[] {
  const raws: string[] = [];
  let raw = '';
  for (const c of Array.from(text)) {
    if (isWhite(c)) {
      raws.push(raw);
      raw = '';
    } else raw += c;
  }
  raws.push(raw);
  const out: LearnWord[] = [];
  let afterEnd = true;
  for (const token of raws) {
    const chars = Array.from(token);
    let from = 0;
    let to = chars.length;
    while (from < to && !isAlnum(chars[from] ?? '')) from++;
    while (to > from && !isAlnum(chars[to - 1] ?? '')) to--;
    let word = chars.slice(from, to);
    const n = word.length;
    if (n > 2 && (word[n - 2] === "'" || word[n - 2] === '\u2019') && (word[n - 1] === 's' || word[n - 1] === 'S')) {
      word = word.slice(0, n - 2);
    }
    if (word.length === 0) continue;
    out.push({ text: word.join(''), start: afterEnd });
    const trimmed = Array.from(token);
    while (trimmed.length > 0 && ['"', "'", '\u201D', '\u2019', ')', ']'].includes(trimmed.at(-1) ?? '')) trimmed.pop();
    afterEnd = ['.', '!', '?'].includes(trimmed.at(-1) ?? '');
  }
  return out;
}

/** The core's learn::runs: the unmatched stretches between matched words. */
function learnRuns(original: LearnWord[], edited: LearnWord[]): [LearnWord[], LearnWord[]][] {
  let prefix = 0;
  while (prefix < original.length && prefix < edited.length && original[prefix]?.text === edited[prefix]?.text) prefix++;
  const rest = Math.min(original.length, edited.length) - prefix;
  let suffix = 0;
  while (suffix < rest && original[original.length - 1 - suffix]?.text === edited[edited.length - 1 - suffix]?.text) suffix++;
  const o = original.slice(prefix, original.length - suffix);
  const e = edited.slice(prefix, edited.length - suffix);
  const table = Array.from({ length: o.length + 1 }, () => new Array<number>(e.length + 1).fill(0));
  const lcs = (i: number, j: number): number => table[i]?.[j] ?? 0;
  for (let i = o.length - 1; i >= 0; i--) {
    const row = table[i] ?? [];
    for (let j = e.length - 1; j >= 0; j--) {
      row[j] = o[i]?.text === e[j]?.text ? lcs(i + 1, j + 1) + 1 : Math.max(lcs(i + 1, j), lcs(i, j + 1));
    }
  }
  const out: [LearnWord[], LearnWord[]][] = [];
  let i = 0;
  let j = 0;
  let fromI = 0;
  let fromJ = 0;
  while (i < o.length && j < e.length) {
    if (o[i]?.text === e[j]?.text) {
      out.push([o.slice(fromI, i), e.slice(fromJ, j)]);
      i++;
      j++;
      fromI = i;
      fromJ = j;
    } else if (lcs(i + 1, j) >= lcs(i, j + 1)) i++;
    else j++;
  }
  out.push([o.slice(fromI), e.slice(fromJ)]);
  return out;
}

/** The Levenshtein distance between two code point sequences. */
function levenshtein(a: string[], b: string[]): number {
  let row = Array.from({ length: b.length + 1 }, (_, k) => k);
  a.forEach((ca, i) => {
    const next = [i + 1];
    b.forEach((cb, j) => {
      const diagonal = row[j] ?? 0;
      next.push(ca === cb ? diagonal : Math.min(diagonal, row[j + 1] ?? 0, next[j] ?? 0) + 1);
    });
    row = next;
  });
  return row.at(-1) ?? 0;
}

/** A predicate that answers whether a lowercased word is an ordinary dictionary word. */
export type Lexicon = (word: string) => boolean;

/** Builds a lazy case-insensitive word-list predicate from whitespace-separated text. */
export function wordList(text: string): Lexicon {
  let words: Set<string> | null = null;
  return (word: string): boolean => {
    if (words === null) {
      words = new Set<string>();
      for (const token of text.split(/\s+/)) {
        if (token !== '') words.add(token.toLowerCase());
      }
    }
    return words.has(word);
  };
}

type Qualification = 'case' | 'structural' | 'spelling';

/** The core's learn::qualify. */
function qualify(o: LearnWord[], e: LearnWord[]): Qualification | null {
  if (o.length === e.length && o.every((w, k) => w.text.toLowerCase() === e[k]?.text.toLowerCase())) {
    const intentional = o.some((w, k) => {
      const a = Array.from(w.text);
      const b = Array.from(e[k]?.text ?? '');
      if (a.length !== b.length) return true;
      return a.some((c, n) => c !== b[n] && (n !== 0 || !w.start));
    });
    return intentional ? 'case' : null;
  }
  const key = (ws: LearnWord[]): string =>
    Array.from(
      ws
        .map((w) => w.text)
        .join(' ')
        .toLowerCase(),
    )
      .filter((c) => c !== ' ' && c !== '-')
      .join('');
  if (key(o) === key(e)) return 'structural';
  const [a] = o;
  const [b] = e;
  if (o.length === 1 && e.length === 1 && a !== undefined && b !== undefined) {
    if (Array.from(b.text).length < MIN_FIX_CHARS) return null;
    const la = Array.from(a.text.toLowerCase());
    const lb = Array.from(b.text.toLowerCase());
    return levenshtein(la, lb) <= Math.max(1, Math.floor(Math.max(la.length, lb.length) / 3)) ? 'spelling' : null;
  }
  return null;
}

/** Whether `text` has no intentional capitalization: all non-uppercase, or title case at sentence start. */
function isPlainCase(text: string, sentenceStart: boolean): boolean {
  return Array.from(text).every((c, i) => !/\p{Uppercase}/u.test(c) || (i === 0 && sentenceStart));
}

/** Whether a qualifying run is vetoed as an ordinary singleton target under `lexicon`. */
function ordinarySingleton(e: LearnWord[], kind: Qualification, lexicon?: Lexicon): boolean {
  if (lexicon === undefined || kind === 'structural' || e.length !== 1) return false;
  const [target] = e;
  return target !== undefined && isPlainCase(target.text, target.start) && lexicon(target.text.toLowerCase());
}

/** The core's learn::candidates_with_lexicon: every qualifying term, in document order. */
export function learnCandidates(original: string, edited: string, lexicon?: Lexicon): string[] {
  const inRange = (n: number): boolean => n >= 1 && n <= MAX_RUN_WORDS;
  const out: string[] = [];
  for (const [o, e] of learnRuns(learnWords(original), learnWords(edited))) {
    if (!inRange(o.length) || !inRange(e.length)) continue;
    const kind = qualify(o, e);
    if (kind === null || ordinarySingleton(e, kind, lexicon)) continue;
    out.push(e.map((w) => w.text).join(' '));
  }
  return out;
}

/** The core's learn::learn_with_lexicon: nothing past MAX_RUNS, else the candidates de-duplicated case-insensitively. */
export function learnTerms(original: string, edited: string, lexicon?: Lexicon): string[] {
  const found = learnCandidates(original, edited, lexicon);
  if (found.length > MAX_RUNS) return [];
  const out: string[] = [];
  for (const term of found) if (!out.some((t) => t.toLowerCase() === term.toLowerCase())) out.push(term);
  return out;
}

/** The core's learn::remember: the new list and the terms placed at its head. */
export function rememberTerms(list: string[], learned: string[], vocabulary: string[]): [string[], string[]] {
  const added = learned.filter((t) => !vocabulary.includes(t));
  const lowered = added.map((t) => t.toLowerCase());
  const next = [...added, ...list.filter((t) => !lowered.includes(t.toLowerCase()))].slice(0, MAX_LEARNED);
  return [next, added];
}

/** Whether `c` joins a word, so it cannot border a match. */
function joins(c: string | undefined): boolean {
  return c !== undefined && (isAlnum(c) || c === '_' || c === '-');
}

/** The core's learn::enforce: learned terms rewritten to their spelling, whole words only. */
export function enforceTerms(text: string, terms: string[]): string {
  const keys: [string, string][] = [];
  for (const term of terms) {
    const key = Array.from(term.toLowerCase())
      .filter((c) => c !== ' ' && c !== '-')
      .join('');
    if (key !== '' && Array.from(key).every(isAlnum)) keys.push([term, key]);
  }
  const chars = Array.from(text);
  let out = '';
  let i = 0;
  while (i < chars.length) {
    let best: [number, string] | null = null;
    if (!joins(chars[i - 1])) {
      let joined = '';
      let at = i;
      for (let k = 0; k < 3 && isAlnum(chars[at] ?? ''); k++) {
        while (isAlnum(chars[at] ?? '')) joined += chars[at++] ?? '';
        const lowered = joined.toLowerCase();
        const found = keys.find(([, key]) => key === lowered);
        if (!joins(chars[at]) && found !== undefined) best = [at, found[0]];
        if (chars[at] !== ' ' && chars[at] !== '-') break;
        at++;
      }
    }
    if (best === null) {
      out += chars[i] ?? '';
      i++;
    } else {
      out += best[1];
      i = best[0];
    }
  }
  return out;
}

type Slot = { state: 'pending' } | { state: 'heard'; text: string | null } | { state: 'failed'; reason: string };

/** What a test reaches through `window.__mockBridge`. */
export interface MockHandle {
  /** Makes `name` ('dictation_act', 'dictation_state', 'transcribe', 'download', 'summarize', 'cleanup', 'notes', 'ollama_models', 'input_devices' or 'window_fullscreen') wait until `release(name)`. */
  hold(name: string): void;
  release(name: string): void;
  /** Every text the mock clipboard was given, in order. */
  readonly copied: string[];
  /** Every action the window asked for, in order, whether or not it was allowed. */
  readonly acts: Action[];
  /** Every settings_set call's settings, in order, whether or not it failed. */
  readonly saved: Settings[];
  /** Every glossary path opened in the text editor, in order. */
  readonly opened: string[];
  /** Where each open panel started (the path it was given), in order. */
  readonly browsed: string[];
  /** How many times ollama_models was called. */
  readonly modelListings: number;
  /** How many times input_devices was called. */
  readonly inputListings: number;
  /** Replaces the other input devices for later listings and Records. */
  setInputs(others: string[]): void;
  /** Puts the window in or out of full screen and tells the listeners. */
  setFullscreen(on: boolean): void;
  /** The fake microphone closes the running part at a silence. */
  split(): void;
  /** From now on `name` fails as ?fail=<name> would (null: nothing fails). */
  setFailing(name: string | null): void;
  /** The name each Export… save panel suggested, in order. */
  readonly exportPanels: string[];
  /** Every file an export wrote, in order. */
  readonly exported: { path: string; markdown: string }[];
  /** Every folder shown in the Finder (library/<id>), in order. */
  readonly revealed: string[];
  /** Every System Settings pane openAccessibility opened, in order. */
  readonly panes: string[];
  /** How many times turning the paste on asked macOS for the permission. */
  readonly pasteRequests: number;
  /** Grants or withdraws the Accessibility permission, as the user would in System Settings. */
  setPastePermission(granted: boolean): void;
  /** Every folder sent on to the Trash (library-trash/<id>, or library/<id> for the automatic clearing), in order. */
  readonly trashed: string[];
  /**
   * The menu bar's Record (or the global toggle) from outside the window, like Engine::record: New
   * first from idle or finished, then Record (both are counted in `acts`); the window hears of it
   * through the change event.
   */
  menuRecord(): Promise<void>;
}

declare global {
  interface Window {
    __mockBridge?: MockHandle;
  }
}

export class Mock {
  private readonly downloadFails: boolean;
  private readonly silent: boolean;
  private readonly flaky: boolean;
  private readonly clipboardFails: boolean;
  private readonly long: boolean;
  private failing: string | null;
  private readonly listeners = new Set<(s: Snapshot) => void>();
  private readonly levelListeners = new Set<(level: number) => void>();
  private readonly othersLevelListeners = new Set<(level: number) => void>();
  private readonly acts: Action[] = [];
  private readonly held = new Map<string, { promise: Promise<void>; open: () => void }>();
  private readonly copied: string[] = [];
  private readonly saved: Settings[] = [];
  private readonly opened: string[] = [];
  private readonly browsed: string[] = [];
  private readonly pick: string | null;
  private readonly picked: string | null;
  private readonly save: string | null;
  private readonly exportPanels: string[] = [];
  private readonly exported: { path: string; markdown: string }[] = [];
  private readonly revealed: string[] = [];
  private readonly panes: string[] = [];
  private pasteRequests = 0;
  /** Whether macOS lets Scriber paste (?pastePermission=granted). */
  private pasteGranted: boolean;
  private readonly trashed: string[] = [];
  /** The entries the last delete holds for Undo (the core's library-trash/). */
  private holding: MockEntry[] = [];
  /** The entry the window shows (showEntry), which the automatic clearing never moves. */
  private shown: string | null = null;
  /** ?refuseMove=<id>: moving that entry out of the library fails. */
  private readonly refuseMove: string | null;
  private readonly attempts = new Map<number, number>();
  private readonly ollamaDown: boolean;
  /** The library; `named` once the user renamed an entry, so a later summary leaves it. */
  private entries: MockEntry[] = [];
  /** The redo running on an entry (one at a time), with its token, its cleanup's input and, after a transcription, Whisper's new text. */
  private redo: { id: string; token: number; source: string; whisper: string | null } | null = null;
  private redos = 0;
  private entryStatus: EntryStatus | null = null;
  private changes: Changes | null = null;
  /** ?redo=fail: every redo's job fails. */
  private readonly redoFails: boolean;
  /** ?others=fail or ?others=silent: the fake system audio will not start, or hears only zeros. */
  private readonly others: string | null;
  /** ?notes=fail: every notes job fails. */
  private readonly notesFail: boolean;
  /** Whether the session is a meeting, why the others are not captured, the entry the session was kept as. */
  private meeting = false;
  private othersError: string | null = null;
  private archived: string | null = null;
  /** A meeting's parts: each slot's track and start. */
  private tracks: { track: 'You' | 'Others'; startMs: number }[] = [];
  private libraryRevision = 0;
  /** mockAudio's data URL, made once. */
  private audioUrl: string | undefined;
  /** ?audio=broken: every entry's audio is BROKEN_AUDIO. */
  private brokenAudio = false;
  private modelListings = 0;
  private inputListings = 0;
  private inputs: InputDevices;
  private microphone: string | null = null;
  private settings: Settings;
  /** Date.now() at the session's first Record, else null. */
  private started: number | null = null;
  /** The mock's learned.txt, newest first. */
  private learnedList: string[] = [];
  /** The mock's vocabulary.txt, as text. */
  private vocabularyText = '';
  /** Whether the vocabulary editor is open (the snapshot's vocabularyView). */
  private viewOpen = false;
  private readonly termSaveFails: boolean;
  /** The terms the last learning Copy added, until Undo, New or Discard. */
  private learned: string[] = [];
  /** The learned list before the last learning Copy, for Undo. */
  private undo: string[] | null = null;

  private phase: Phase = 'idle';
  private slots: Slot[] = [];
  private recordedMs = 0;
  private since: number | null = null;
  /** The silence split read at the last Record or Resume, like the core; 0 is off. */
  private splitMs = 0;
  private text = '';
  /** Whisper's text of the finished session, before the learned spellings (the core's raw). */
  private raw: string | null = null;
  /** The core's cleaning: the cleanup job is outstanding. */
  private cleaning = false;
  private error: string | null = null;
  private notice: string | null = null;
  private revision = 0;
  /** Bumped by New and Discard, so a late result from a discarded session is ignored. */
  private session = 0;
  private modelPresent: boolean;
  /** Bytes received while the model downloads, else null. */
  private received: number | null = null;
  private downloadError: string | null = null;
  private downloads = 0;
  private fullscreenOn: boolean;
  private readonly fullscreenListeners = new Set<(on: boolean) => void>();
  private levelTimer: ReturnType<typeof setInterval> | null = null;
  private levelCount = 0;
  private readonly lexicon: Lexicon | undefined;

  constructor(search: string, lexicon?: string | Lexicon) {
    this.lexicon = typeof lexicon === 'string' ? wordList(lexicon) : lexicon;
    const params = new URLSearchParams(search);
    // ?hold=<name> holds a call from the start, before launch's download can begin.
    for (const name of params.getAll('hold')) this.handle.hold(name);
    const model = params.get('model');
    this.modelPresent = model !== 'download' && model !== 'fail';
    this.downloadFails = model === 'fail';
    this.silent = params.get('mic') === 'silent';
    this.flaky = params.get('transcribe') === 'fail';
    this.clipboardFails = params.get('clipboard') === 'fail';
    this.long = params.get('long') === '1';
    this.failing = params.get('fail');
    this.fullscreenOn = params.get('fullscreen') === '1';
    this.ollamaDown = params.get('ollama') === 'down';
    this.settings = {
      summaries: params.get('summaries') !== 'off',
      libraryOpen: params.get('libraryOpen') !== '0',
      vocabulary: '',
      cleanup: params.get('cleanup') === 'on',
      summaryModel: params.get('summaryModel') ?? '',
      cleanupModel: params.get('cleanupModel') ?? '',
      libraryWidth: Number(params.get('libraryWidth') ?? LIBRARY_WIDTH_DEFAULT),
      inputDevice: params.get('inputDevice') ?? '',
      silenceSplitMs: Number(params.get('silenceSplitMs') ?? '0'),
      keepSegments: params.get('keepSegments') === '1',
      learnedVocabulary: params.get('learnedVocabulary') ?? DEFAULT_LEARNED_VOCABULARY,
      modelFolder: params.get('modelFolder') ?? DEFAULT_MODEL_FOLDER,
      // A URL query decodes '+' as a space; a shortcut never holds one.
      toggleShortcut: storedShortcut((params.get('toggleShortcut') ?? '').replaceAll(' ', '+')),
      // Raw; the read rule is applied in resolved(), like the core's load.
      pauseShortcut: (params.get('pauseShortcut') ?? '').replaceAll(' ', '+'),
      copySound: params.get('copySound') !== 'off',
      trashAfterDays: Number(params.get('trashAfterDays') ?? '0'),
      pasteIntoApp: params.get('pasteIntoApp') === 'on',
      pastePermission: false,
      cleanupBackend: params.get('cleanupBackend') === 'claude' ? 'claude' : 'ollama',
      meetingConsent: params.get('meetingConsent') === '1',
    };
    this.pasteGranted = params.get('pastePermission') === 'granted';
    this.refuseMove = params.get('refuseMove');
    this.redoFails = params.get('redo') === 'fail';
    this.others = params.get('others');
    this.notesFail = params.get('notes') === 'fail';
    const terms = params.get('terms');
    if (terms === 'some') {
      this.vocabularyText = SOME_VOCABULARY;
      this.learnedList = [...SOME_LEARNED];
    } else if (terms === 'many') {
      this.vocabularyText = Array.from({ length: 40 }, (_, k) => `Term ${String(k + 1).padStart(2, '0')}\n`).join('');
      this.learnedList = Array.from({ length: 40 }, (_, k) => `learned${String(k + 1).padStart(2, '0')}`);
    }
    this.termSaveFails = params.get('termSave') === 'fail';
    const inputs = params.get('inputs');
    this.inputs =
      inputs === 'none'
        ? { defaultDevice: null, others: [] }
        : {
            defaultDevice: MOCK_DEFAULT_INPUT,
            others:
              inputs === 'many'
                ? Array.from({ length: 30 }, (_, k) => `Microphone ${String(k + 1).padStart(2, '0')}`)
                : inputs === 'long'
                  ? ['L'.repeat(80)]
                  : [...MOCK_INPUTS],
          };
    const pick = params.get('pick') ?? MOCK_PICK;
    this.pick = pick === 'cancel' ? null : pick;
    this.picked = params.get('picked') ?? null;
    this.save = params.get('save');
    const audio = params.get('audio') === 'none' ? null : 'audio.wav';
    this.brokenAudio = params.get('audio') === 'broken';
    const keepsRaw = params.get('raw') === '1';
    this.entries = Array.from({ length: Number(params.get('library') ?? '0') }, (_, k) => {
      const entry = preloaded(k);
      return { ...entry, audio, whisper: keepsRaw ? rawOf(entry.transcript) : null };
    });
    const left = Number(params.get('leftover') ?? '0');
    if (left > 0) {
      this.slots = Array.from({ length: left }, () => ({ state: 'failed', reason: 'interrupted' }));
      this.phase = 'failed';
      this.error = leftover(left);
    }
    // The core's launch: the automatic clearing (no bump), then a missing model starts downloading.
    this.clearOld();
    if (!this.modelPresent) void this.download();
  }

  get handle(): MockHandle {
    const listings = (): number => this.modelListings;
    const inputListings = (): number => this.inputListings;
    const pasteRequests = (): number => this.pasteRequests;
    return {
      hold: (name) => {
        let open = (): void => undefined;
        const promise = new Promise<void>((resolve) => {
          open = resolve;
        });
        this.held.set(name, { promise, open });
      },
      release: (name) => {
        this.held.get(name)?.open();
        this.held.delete(name);
      },
      copied: this.copied,
      acts: this.acts,
      saved: this.saved,
      opened: this.opened,
      browsed: this.browsed,
      setFullscreen: (on) => {
        this.fullscreenOn = on;
        for (const cb of this.fullscreenListeners) cb(on);
      },
      get modelListings() {
        return listings();
      },
      get inputListings() {
        return inputListings();
      },
      setInputs: (others) => {
        this.inputs = { ...this.inputs, others: [...others] };
      },
      split: () => {
        this.split();
      },
      setFailing: (name) => {
        this.failing = name;
      },
      exportPanels: this.exportPanels,
      exported: this.exported,
      revealed: this.revealed,
      panes: this.panes,
      get pasteRequests() {
        return pasteRequests();
      },
      setPastePermission: (granted) => {
        this.pasteGranted = granted;
      },
      trashed: this.trashed,
      menuRecord: async () => {
        if (this.phase === 'idle' || this.phase === 'finished') await this.act('new', '');
        await this.act('record', '');
        this.announce();
      },
    };
  }

  async version(): Promise<string> {
    await this.gate('app_version');
    if (this.failing === 'app_version') throw new Error('Mock failure: app_version');
    return MOCK_VERSION;
  }

  snapshot(): Snapshot {
    return {
      revision: this.revision,
      phase: this.phase,
      recordedMs: this.recordedMs,
      segments: this.slots.length,
      pending: this.slots.filter((s) => s.state === 'pending').length,
      text: this.text,
      error: this.error,
      notice: this.notice,
      modelError: this.modelError(),
      download: this.received === null ? null : ({ receivedBytes: this.received, totalBytes: MODEL_BYTES } satisfies Download),
      libraryRevision: this.libraryRevision,
      microphone: this.microphone,
      learned: [...this.learned],
      partial: join(this.slots.map((s) => (s.state === 'heard' ? s.text : null))),
      rawText: this.phase === 'finished' ? this.raw : null,
      postProcessing: this.phase === 'transcribing' && this.cleaning,
      entryStatus: this.entryStatus === null ? null : { ...this.entryStatus },
      changes: this.changes === null ? null : { id: this.changes.id, parts: this.changes.parts.map((p) => ({ ...p })) },
      vocabularyView: this.viewOpen ? this.vocabularyView() : null,
      meeting: this.meeting,
      othersError: this.othersError,
      archived: this.archived,
    };
  }

  /** The core's view: both lists as the files hold them. */
  private vocabularyView(): VocabularyView {
    return { vocabulary: glossaryEntries(this.vocabularyText), learned: [...this.learnedList] };
  }

  /** The core's model_error: why the model is missing, unless it is downloading. */
  private modelError(): string | null {
    if (this.modelPresent || this.received !== null) return null;
    return this.downloadError === null ? modelMissing(`${this.resolved().modelFolder}/ggml-large-v3-turbo.bin`) : downloadFailed(this.downloadError);
  }

  private async gate(name: string): Promise<void> {
    await this.held.get(name)?.promise;
  }

  async state(): Promise<Snapshot> {
    await this.gate('dictation_state');
    if (this.failing === 'dictation_state') throw new Error('Mock failure: dictation_state');
    return this.snapshot();
  }

  /** Rejects when `?fail=<name>` names this call. */
  private check(name: string): void {
    if (this.failing === name) throw new Error(`Mock failure: ${name}`);
  }

  /** The core's library::search: summary or transcript contains `query`, any case, whitespace runs as one space; all when blank. */
  async libraryList(query = ''): Promise<LibraryEntry[]> {
    await this.gate('library_list');
    this.check('library_list');
    const needle = collapse(query.toLowerCase());
    const found = (text: string): boolean => collapse(text.toLowerCase()).includes(needle);
    return [...this.entries]
      .sort(newestFirst)
      .filter((e) => found(e.summary) || found(e.transcript))
      .map(({ id, title: t, summary, audio, whisper, kind, notes }) => ({ id, title: t, summary, audio, raw: whisper !== null, kind, notes }));
  }

  /** Where the webview reads entry `id`'s audio (in Tauri, the asset URL of its file): here a data URL of mockAudio, or with ?audio=broken one that cannot play; the entry must be listed. */
  async libraryAudio(id: string): Promise<string> {
    await Promise.resolve();
    this.check('library_audio');
    this.listed(id);
    if (this.brokenAudio) return BROKEN_AUDIO;
    this.audioUrl ??= mockAudio();
    return this.audioUrl;
  }

  async libraryGet(id: string): Promise<string> {
    await this.gate('library_get');
    this.check('library_get');
    const entry = this.entries.find((e) => e.id === id);
    if (entry === undefined) throw new Error(NOT_IN_LIBRARY);
    return entry.transcript;
  }

  async libraryCopy(id: string): Promise<void> {
    const text = await this.libraryGet(id);
    this.check('library_copy');
    if (this.clipboardFails) throw new Error('Could not copy to the clipboard: pasteboard unavailable');
    this.copied.push(text);
  }

  async settingsGet(): Promise<Settings> {
    await this.gate('settings_get');
    this.check('settings_get');
    return this.resolved();
  }

  /** The settings as the engine answers them: the glossary always a path, the models always named. */
  private resolved(): Settings {
    return {
      ...this.settings,
      vocabulary: this.settings.vocabulary || MOCK_VOCABULARY,
      summaryModel: this.settings.summaryModel || MOCK_DEFAULT_MODEL,
      cleanupModel: this.settings.cleanupModel || MOCK_DEFAULT_MODEL,
      libraryWidth: storedWidth(this.settings.libraryWidth),
      silenceSplitMs: storedSplit(this.settings.silenceSplitMs),
      trashAfterDays: storedTrashAfter(this.settings.trashAfterDays),
      learnedVocabulary: this.settings.learnedVocabulary || DEFAULT_LEARNED_VOCABULARY,
      modelFolder: this.settings.modelFolder || DEFAULT_MODEL_FOLDER,
      toggleShortcut: storedShortcut(this.settings.toggleShortcut),
      pauseShortcut: storedPauseShortcut(this.settings.pauseShortcut, storedShortcut(this.settings.toggleShortcut)),
      pastePermission: this.pasteGranted,
    };
  }

  async settingsSet(settings: Settings): Promise<Settings> {
    this.saved.push({ ...settings });
    await this.gate('settings_set');
    this.check('settings_set');
    // The engine's write rule: '' keeps the saved glossary, the default is saved as ''.
    const vocabulary =
      settings.vocabulary === '' ? this.settings.vocabulary : settings.vocabulary === MOCK_VOCABULARY ? '' : settings.vocabulary;
    const learnedVocabulary =
      settings.learnedVocabulary === '' ? this.settings.learnedVocabulary : settings.learnedVocabulary === DEFAULT_LEARNED_VOCABULARY ? '' : settings.learnedVocabulary;
    const modelFolder =
      settings.modelFolder === '' ? this.settings.modelFolder : settings.modelFolder === DEFAULT_MODEL_FOLDER ? '' : settings.modelFolder;
    // Turning the paste on asks macOS once while it does not let Scriber paste; the mock's macOS never grants it.
    if (settings.pasteIntoApp && !this.settings.pasteIntoApp && !this.pasteGranted) this.pasteRequests += 1;
    this.settings = {
      ...settings,
      vocabulary,
      learnedVocabulary,
      modelFolder,
      summaryModel: stored(settings.summaryModel, this.settings.summaryModel),
      cleanupModel: stored(settings.cleanupModel, this.settings.cleanupModel),
      // settings.json owns the hidden key: a change made in the app never touches it.
      keepSegments: this.settings.keepSegments,
    };
    return this.resolved();
  }

  /** The installed Ollama models, or a rejection under ?ollama=down. */
  async ollamaModels(): Promise<string[]> {
    this.modelListings += 1;
    await this.gate('ollama_models');
    if (this.ollamaDown) throw new Error(OLLAMA_DOWN);
    return [...MOCK_MODELS];
  }

  /** The input devices: the default and the others (see ?inputs= and setInputs). */
  async inputDevices(): Promise<InputDevices> {
    this.inputListings += 1;
    await this.gate('input_devices');
    this.check('input_devices');
    return { defaultDevice: this.inputs.defaultDevice, others: [...this.inputs.others] };
  }

  /** The core's device choice at Record and Resume: what opens, and the notice. */
  private openInput(): { name: string; notice: string | null } {
    const wanted = this.settings.inputDevice;
    const { defaultDevice, others } = this.inputs;
    if (wanted !== '' && (wanted === defaultDevice || others.includes(wanted))) return { name: wanted, notice: null };
    if (defaultDevice === null) throw new Error(NO_INPUT);
    return { name: defaultDevice, notice: wanted === '' ? null : inputFallback(wanted, defaultDevice) };
  }

  /** The open panel: the ?pick= file, or null when cancelled. */
  async pickVocabularyFile(current: string): Promise<string | null> {
    await this.gate('pick_vocabulary_file');
    this.browsed.push(current);
    this.check('pick_vocabulary_file');
    return this.pick;
  }

  /** The open panel for the model's folder: the ?picked= path, else /mock/Models; null when cancelled. */
  async pickModelFolder(current: string): Promise<string | null> {
    await this.gate('pick_model_folder');
    this.browsed.push(current);
    this.check('pick_model_folder');
    return this.picked === 'cancel' ? null : this.picked ?? '/mock/Models';
  }

  /** Export…'s save panel, suggesting `name`: the ?save= path, else MOCK_SAVE_FOLDER/<name>; null when cancelled. */
  async pickExportFile(name: string): Promise<string | null> {
    await this.gate('save_panel');
    this.exportPanels.push(name);
    if (this.save === 'cancel') return null;
    return this.save ?? `${MOCK_SAVE_FOLDER}/${name}`;
  }

  /** Opens the glossary in the text editor (the engine creates it first). */
  async vocabularyOpen(): Promise<void> {
    await this.gate('vocabulary_open');
    if (this.failing === 'vocabulary_open') throw new Error(OPEN_FAILED);
    this.opened.push(this.resolved().vocabulary);
  }

  /** Opens the learned list in the text editor (the engine creates it first). */
  async learnedVocabularyOpen(): Promise<void> {
    await this.gate('learned_vocabulary_open');
    if (this.failing === 'learned_vocabulary_open') throw new Error(OPEN_FAILED);
    this.opened.push(this.resolved().learnedVocabulary);
  }

  onChange(cb: (s: Snapshot) => void): () => void {
    this.listeners.add(cb);
    return () => this.listeners.delete(cb);
  }

  async fullscreen(): Promise<boolean> {
    await this.gate('window_fullscreen');
    this.check('window_fullscreen');
    return this.fullscreenOn;
  }

  onFullscreen(cb: (on: boolean) => void): () => void {
    this.fullscreenListeners.add(cb);
    return () => this.fullscreenListeners.delete(cb);
  }

  onLevel(cb: (level: number) => void): () => void {
    this.levelListeners.add(cb);
    return () => this.levelListeners.delete(cb);
  }

  /** The system audio's level while a meeting records (the core's Event::OthersLevel). */
  onOthersLevel(cb: (level: number) => void): () => void {
    this.othersLevelListeners.add(cb);
    return () => this.othersLevelListeners.delete(cb);
  }

  private announce(): void {
    const snapshot = this.snapshot();
    for (const cb of this.listeners) cb(snapshot);
  }

  /** The core's `apply`: refuse what the phase does not allow, else act, refresh the changes shown and answer. */
  async act(action: Action, text: string): Promise<Snapshot> {
    this.acts.push(action);
    await this.gate('dictation_act');
    if (this.failing === action) throw new Error(`Mock failure: ${action}`);
    this.applied(action, text);
    this.refreshChanges();
    return this.snapshot();
  }

  /** The actions themselves (the core's match in `apply`). */
  private applied(action: Action, text: string): void {
    if (action === 'downloadModel') {
      if (this.modelPresent || this.received !== null) throw new Error(NO_DOWNLOAD);
      this.received = 0;
      this.revision += 1;
      void this.download();
      return;
    }
    if (action === 'deleteEntry') {
      this.deleteEntries([text]);
      return;
    }
    if (action === 'deleteEntries') {
      this.deleteEntries(this.ids(text));
      return;
    }
    if (action === 'undoDelete') {
      this.undoDelete();
      return;
    }
    if (action === 'finishDelete') {
      this.finishDelete();
      return;
    }
    if (action === 'showEntry') {
      this.shown = text === '' ? null : text;
      this.revision += 1;
      return;
    }
    if (action === 'renameEntry') {
      this.renameEntry(text);
      return;
    }
    if (action === 'exportEntry') {
      this.exportEntry(text);
      return;
    }
    if (action === 'revealEntry') {
      this.revealEntry(text);
      return;
    }
    if (action === 'openAccessibility' || action === 'openAudioCapture') {
      this.panes.push(action === 'openAccessibility' ? ACCESSIBILITY_PANE : AUDIO_CAPTURE_PANE);
      this.revision += 1;
      return;
    }
    if (action === 'writeNotes') {
      this.writeNotes(text);
      return;
    }
    if (action === 'copyNotes') {
      this.copyNotes(text);
      return;
    }
    if (action === 'recordMeeting') {
      if (this.phase !== 'ready') throw new Error(refusal(action, this.phase));
      this.start(action);
      this.revision += 1;
      return;
    }
    if (action === 'editEntry') {
      this.editEntry(text);
      return;
    }
    if (action === 'cleanEntry') {
      this.cleanEntry(text);
      return;
    }
    if (action === 'transcribeEntry') {
      this.transcribeEntry(text);
      return;
    }
    if (action === 'showChanges') {
      this.changes = text === '' ? null : this.changesFor(text);
      this.revision += 1;
      return;
    }
    if (action === 'openVocabulary' || action === 'closeVocabulary') {
      this.viewOpen = action === 'openVocabulary';
      this.revision += 1;
      return;
    }
    if (action === 'addTerm' || action === 'removeTerm' || action === 'promoteTerm') {
      this.editTerms(action, text);
      this.revision += 1;
      return;
    }
    if (!LEGAL[this.phase].includes(action)) throw new Error(refusal(action, this.phase));
    const closed: number[] = [];
    switch (action) {
      case 'new':
      case 'discard':
        this.stopLevels();
        this.reset();
        break;
      case 'record':
      case 'resume':
        this.start(action);
        break;
      case 'pause':
        this.notice = null;
        this.stopLevels();
        closed.push(...this.close());
        this.phase = 'paused';
        break;
      case 'done':
        this.notice = null;
        this.stopLevels();
        if (this.phase === 'recording') closed.push(...this.close());
        this.phase = 'transcribing';
        this.settle();
        break;
      case 'retry':
        this.notice = null;
        this.error = null;
        this.slots = this.slots.map((s, i) => {
          if (s.state !== 'failed') return s;
          closed.push(i);
          return { state: 'pending' };
        });
        this.phase = 'transcribing';
        this.settle();
        break;
      case 'copy':
        if (this.clipboardFails) throw new Error('Could not copy to the clipboard: pasteboard unavailable');
        this.copied.push(text);
        this.learnFrom(text);
        this.text = text;
        this.notice = COPIED;
        break;
      case 'accept':
        this.learnFrom(text);
        this.text = text;
        break;
      case 'undoLearn':
        if (this.undo !== null) {
          this.learnedList = this.undo;
          this.learned = [];
          this.undo = null;
        }
        break;
    }
    this.revision += 1;
    for (const index of closed) void this.transcribe(index);
  }

  /** Record, Record meeting and Resume: opens the input (and, in a meeting, the fake system audio) and records. */
  private start(action: 'record' | 'recordMeeting' | 'resume'): void {
    if (!this.modelPresent) throw new Error(this.modelError() ?? DOWNLOADING);
    const opened = this.openInput();
    this.microphone = opened.name;
    this.notice = opened.notice;
    if (action !== 'resume') this.started ??= Date.now();
    if (action === 'recordMeeting') this.meeting = true;
    const split = this.resolved().silenceSplitMs;
    this.splitMs = this.meeting && split === 0 ? MEETING_SPLIT_MS : split;
    if (this.meeting) this.othersError = this.others === 'fail' ? othersNotCaptured(OTHERS_REASON) : null;
    this.since = Date.now();
    this.phase = 'recording';
    this.startLevels();
  }

  /** The core's write_notes: a listed meeting, outside dictation, one redo at a time. */
  private writeNotes(id: string): void {
    const entry = this.mayRedo('writeNotes', id);
    if (entry.kind !== 'meeting') throw new Error(NOT_A_MEETING);
    this.notesJob(this.startRedo(id, entry.transcript, null, WRITING_NOTES));
    this.revision += 1;
  }

  /** The core's copy_notes: a listed entry's notes to the clipboard. */
  private copyNotes(id: string): void {
    const entry = this.listed(id);
    if (entry.notes === null) throw new Error(NO_NOTES);
    if (this.clipboardFails) throw new Error('Could not copy to the clipboard: pasteboard unavailable');
    this.copied.push(entry.notes);
    this.revision += 1;
  }

  /** A notes job: MOCK_NOTES once 'notes' is not held (a failure under ?notes=fail). */
  private notesJob(token: number): void {
    void (async () => {
      await Promise.resolve();
      await this.gate('notes');
      const redo = this.takeRedo(token);
      if (redo !== null) {
        const entry = this.listed(redo.id);
        if (this.notesFail) this.say(redo.id, 'failed', notesFailed(NOTES_REASON));
        else {
          entry.notes = MOCK_NOTES;
          this.libraryRevision += 1;
          this.revision += 1;
          this.say(redo.id, 'done', NOTES_WRITTEN);
        }
      }
      this.announce();
    })();
  }

  /** The core's add_term, remove_term and promote_term. */
  private editTerms(action: 'addTerm' | 'removeTerm' | 'promoteTerm', text: string): void {
    if (action === 'promoteTerm') {
      const list = removeLearned(this.learnedList, text);
      const line = addLine(this.vocabularyText, checkTerm(text, ''));
      this.saveTerms('vocabulary');
      this.vocabularyText = line;
      this.saveTerms('learned');
      this.learnedList = list;
      this.forget(text);
      return;
    }
    const fields = this.termRequest(action, text);
    const list = fields.list;
    if (action === 'removeTerm' && list === 'vocabulary') {
      const next = removeLine(this.vocabularyText, fields.term);
      this.saveTerms(list);
      this.vocabularyText = next;
    } else if (action === 'removeTerm') {
      const next = removeLearned(this.learnedList, fields.term);
      this.saveTerms(list);
      this.learnedList = next;
      this.forget(fields.term);
    } else if (list === 'vocabulary') {
      const next = addLine(this.vocabularyText, checkTerm(fields.term, fields.spoken));
      this.saveTerms(list);
      this.vocabularyText = next;
    } else {
      if (fields.spoken !== '') throw new Error(badRequest(action));
      const term = checkTerm(fields.term, '').term;
      const glossary = glossaryEntries(this.vocabularyText);
      const next = addLearned(this.learnedList, term, glossary, MAX_LEARNED);
      this.saveTerms(list);
      this.learnedList = next;
      if (this.undo !== null) {
        try {
          this.undo = addLearned(this.undo, term, glossary, MAX_LEARNED);
        } catch {
          // The core keeps the Undo list as it is when it already holds the term.
        }
      }
    }
  }

  /** The core's parse of a TermAdd (list, term, spoken) or TermRemove (list, term): exact keys, strings, a known list. */
  private termRequest(action: 'addTerm' | 'removeTerm', text: string): { list: TermList; term: string; spoken: string } {
    const keys = action === 'addTerm' ? ['list', 'spoken', 'term'] : ['list', 'term'];
    let parsed: unknown = null;
    try {
      parsed = JSON.parse(text);
    } catch {
      // Refused below, like any other shape.
    }
    const fields = typeof parsed === 'object' && parsed !== null && !Array.isArray(parsed) ? (parsed as Record<string, unknown>) : {};
    const exact = Object.keys(fields).sort().join() === keys.join();
    if (!exact || !keys.every((k) => typeof fields[k] === 'string') || !['vocabulary', 'learned'].includes(fields.list as string))
      throw new Error(badRequest(action));
    const strings = fields as Record<string, string>;
    return { list: strings.list as TermList, term: strings.term ?? '', spoken: strings.spoken ?? '' };
  }

  /** A write of `list`, which fails under ?termSave=fail. */
  private saveTerms(list: TermList): void {
    if (this.termSaveFails) throw new Error(termSaveFailed(list, TERM_SAVE_REASON));
  }

  /** The core's forget: the term leaves the Copy's learned terms and the list Undo would restore. */
  private forget(term: string): void {
    const lowered = term.toLowerCase();
    this.learned = this.learned.filter((t) => t.toLowerCase() !== lowered);
    if (this.undo !== null) this.undo = this.undo.filter((t) => t.toLowerCase() !== lowered);
  }

  /** Sets entry `id`'s status. */
  private say(id: string, state: EntryStatus['state'], text: string): void {
    this.entryStatus = { id, state, text };
  }

  /** The core's edit_entry: written with the text before it kept as raw, learned from like Copy, the library bumped. */
  private editEntry(text: string): void {
    const [id, edited] = this.request('editEntry', text, ['id', 'text']);
    const entry = this.listed(id);
    if (this.redo?.id === id) throw new Error(ENTRY_BUSY);
    if (entry.transcript === edited) {
      this.say(id, 'done', NO_EDIT);
      this.revision += 1;
      return;
    }
    const before = entry.transcript;
    entry.whisper ??= before;
    entry.transcript = edited;
    if (entry.excerpt === true) entry.summary = excerpt(edited);
    const learned = this.rememberEntry(learnCandidates(before, edited, this.lexicon));
    this.libraryRevision += 1;
    this.revision += 2;
    this.say(id, 'done', withLearned(SAVED, learned));
  }

  /** The core's remember_terms for an entry: into the learned list only; answers the terms placed. */
  private rememberEntry(found: string[]): string[] {
    if (found.length === 0 || found.length > MAX_RUNS) return [];
    const terms: string[] = [];
    for (const term of found) if (!terms.some((t) => t.toLowerCase() === term.toLowerCase())) terms.push(term);
    const [next, added] = rememberTerms(this.learnedList, terms, glossaryTerms(this.vocabularyText));
    if (added.length > 0) this.learnedList = next;
    return added;
  }

  /** The core's may_redo: not while dictating, only a listed entry, one redo at a time. */
  private mayRedo(action: Action, id: string): MockEntry {
    if (this.phase === 'recording' || this.phase === 'paused' || this.phase === 'transcribing') throw new Error(dictating(action));
    const entry = this.listed(id);
    if (this.redo !== null) throw new Error(ENTRY_BUSY);
    return entry;
  }

  /** The core's start_redo: answers the new redo's token. */
  private startRedo(id: string, source: string, whisper: string | null, text: string): number {
    this.redos += 1;
    this.redo = { id, token: this.redos, source, whisper };
    this.say(id, 'working', text);
    return this.redos;
  }

  /** The core's clean_entry: a cleanup job from Whisper's text (raw, else the transcript). */
  private cleanEntry(id: string): void {
    const entry = this.mayRedo('cleanEntry', id);
    if (entry.kind === 'meeting') throw new Error(MEETING_ENTRY);
    const token = this.startRedo(id, entry.whisper ?? entry.transcript, null, CLEANING_AGAIN);
    this.revision += 1;
    void this.redoCleanup(token);
  }

  /** The core's transcribe_entry: refused without the model or audio, else a transcription job. */
  private transcribeEntry(id: string): void {
    const entry = this.mayRedo('transcribeEntry', id);
    if (entry.kind === 'meeting') throw new Error(MEETING_ENTRY);
    if (!this.modelPresent) throw new Error(this.modelError() ?? DOWNLOADING);
    if (entry.audio === null) throw new Error(NO_AUDIO);
    const token = this.startRedo(id, '', null, TRANSCRIBING_AGAIN);
    this.revision += 1;
    void this.redoTranscribe(token);
  }

  /** The core's take_redo: the redo with `token`, over; one whose entry went says so. */
  private takeRedo(token: number): { id: string; source: string; whisper: string | null } | null {
    if (this.redo?.token !== token) return null;
    const redo = this.redo;
    this.redo = null;
    this.revision += 1;
    if (this.entries.some((e) => e.id === redo.id)) return redo;
    this.say(redo.id, 'failed', NOT_IN_LIBRARY);
    return null;
  }

  /** A redo's transcription job: hears HEARD_AGAIN once 'transcribe' is not held; with cleanup on, a cleanup follows. */
  private async redoTranscribe(token: number): Promise<void> {
    await Promise.resolve();
    await this.gate('transcribe');
    const redo = this.takeRedo(token);
    if (redo !== null) {
      if (this.redoFails) this.say(redo.id, 'failed', transcribeFailed(REDO_FAILED));
      else if (this.settings.cleanup) void this.redoCleanup(this.startRedo(redo.id, HEARD_AGAIN, HEARD_AGAIN, CLEANING_AGAIN));
      else this.redone(redo.id, HEARD_AGAIN, HEARD_AGAIN, TRANSCRIBED_AGAIN);
    }
    this.refreshChanges();
    this.announce();
  }

  /** A redo's cleanup job: answers its text unchanged once 'cleanup' is not held (or fails under ?redo=fail). */
  private async redoCleanup(token: number): Promise<void> {
    await Promise.resolve();
    await this.gate('cleanup');
    const redo = this.takeRedo(token);
    if (redo !== null) {
      if (!this.redoFails) this.redone(redo.id, redo.whisper, redo.source, redo.whisper === null ? CLEANED_AGAIN : TRANSCRIBED_AGAIN);
      else if (redo.whisper !== null) this.redone(redo.id, redo.whisper, redo.whisper, cleanupNotUsed(REDO_CLEANUP_FAILED));
      else this.say(redo.id, 'failed', cleanFailed(REDO_CLEANUP_FAILED));
    }
    this.refreshChanges();
    this.announce();
  }

  /** The core's redone: the result (with the learned spellings) written into the entry, unless a cleanup left it as it is. */
  private redone(id: string, whisper: string | null, text: string, done: string): void {
    const entry = this.listed(id);
    const final = enforceTerms(text, this.learnedList);
    if (whisper === null && entry.transcript === final) {
      this.say(id, 'done', CLEANUP_UNCHANGED);
      return;
    }
    entry.whisper = whisper ?? entry.whisper ?? entry.transcript;
    entry.transcript = final;
    if (entry.excerpt === true) entry.summary = excerpt(final);
    this.libraryRevision += 1;
    this.revision += 1;
    this.say(id, 'done', done);
  }

  /** The core's changes_for: the session's (rawText to text) or an entry's (raw to transcript). */
  private changesFor(target: string): Changes {
    if (target === 'session') {
      if (this.phase !== 'finished' || this.raw === null) throw new Error(NO_RAW);
      return { id: target, parts: diff(this.raw, this.text) };
    }
    const entry = this.listed(target);
    if (entry.whisper === null) throw new Error(NO_RAW);
    return { id: target, parts: diff(entry.whisper, entry.transcript) };
  }

  /** The core's refresh_changes: recomputed, or gone when they can no longer be. */
  private refreshChanges(): void {
    if (this.changes === null) return;
    try {
      this.changes = this.changesFor(this.changes.id);
    } catch {
      this.changes = null;
    }
  }

  private reset(): void {
    this.session += 1;
    this.slots = [];
    this.attempts.clear();
    this.recordedMs = 0;
    this.since = null;
    this.splitMs = 0;
    this.text = '';
    this.raw = null;
    this.cleaning = false;
    this.error = null;
    this.notice = null;
    this.started = null;
    this.microphone = null;
    this.learned = [];
    this.undo = null;
    this.meeting = false;
    this.othersError = null;
    this.archived = null;
    this.tracks = [];
    this.phase = 'ready';
  }

  /** The core's learn_from: learns the corrections from the shown transcript to `edited`. */
  private learnFrom(edited: string): void {
    const found = learnCandidates(this.text, edited, this.lexicon);
    if (found.length === 0 || found.length > MAX_RUNS) return;
    const terms: string[] = [];
    for (const term of found) if (!terms.some((t) => t.toLowerCase() === term.toLowerCase())) terms.push(term);
    const [next, added] = rememberTerms(this.learnedList, terms, glossaryTerms(this.vocabularyText));
    if (added.length === 0) return;
    this.undo = this.learnedList;
    this.learnedList = next;
    this.learned = added;
  }

  /** The core's split: the fake microphone closed the running part at a silence, and recording goes on. */
  private split(): void {
    if (this.phase !== 'recording' || this.splitMs === 0) return;
    const indexes = this.close();
    this.since = Date.now();
    this.revision += 1;
    for (const index of indexes) void this.transcribe(index);
    this.announce();
  }

  /** Closes the running segment (and in a meeting the system audio's, when it captures); returns their indexes. */
  private close(): number[] {
    const startMs = this.recordedMs;
    this.recordedMs += Date.now() - (this.since ?? Date.now());
    this.since = null;
    this.slots.push({ state: 'pending' });
    this.tracks.push({ track: 'You', startMs });
    if (!this.meeting || this.others === 'fail') return [this.slots.length - 1];
    this.slots.push({ state: 'pending' });
    this.tracks.push({ track: 'Others', startMs });
    return [this.slots.length - 2, this.slots.length - 1];
  }

  /** The worker: transcribes segment `index` once 'transcribe' is not held. */
  private async transcribe(index: number): Promise<void> {
    const session = this.session;
    await this.gate('transcribe');
    if (session !== this.session || this.slots[index]?.state !== 'pending') return;
    const attempt = (this.attempts.get(index) ?? 0) + 1;
    this.attempts.set(index, attempt);
    this.slots[index] =
      this.flaky && attempt === 1
        ? { state: 'failed', reason: 'model exploded' }
        : { state: 'heard', text: this.heardIn(index) };
    this.revision += 1;
    if (this.phase === 'transcribing') this.settle();
    this.announce();
  }

  /** What part `index` heard: the others' words on the system audio's track (nothing under ?others=silent), else yours. */
  private heardIn(index: number): string | null {
    if (this.meeting && this.tracks[index]?.track === 'Others') return this.others === 'silent' ? null : othersHeard(index);
    return this.silent ? null : heard(index, this.long);
  }

  /** The fake microphone: a level every LEVEL_MS while recording; in a meeting whose system audio started, its level too (0 when silent). */
  private startLevels(): void {
    const others = this.meeting && this.others !== 'fail';
    this.levelTimer = setInterval(() => {
      const n = this.levelCount;
      this.levelCount += 1;
      for (const cb of this.levelListeners) cb(syntheticLevel(n));
      if (!others) return;
      const level = this.others === 'silent' ? 0 : syntheticOthersLevel(n);
      for (const cb of this.othersLevelListeners) cb(level);
    }, LEVEL_MS);
  }

  private stopLevels(): void {
    if (this.levelTimer !== null) clearInterval(this.levelTimer);
    this.levelTimer = null;
  }

  /** The core's download job: progress each step, then the model is in place (or, once, a failure). */
  private async download(): Promise<void> {
    this.downloads += 1;
    const attempt = this.downloads;
    this.received = 0;
    for (let step = 1; step <= DOWNLOAD_STEPS; step++) {
      await this.gate('download');
      await new Promise((resolve) => setTimeout(resolve, DOWNLOAD_STEP_MS));
      if (this.downloadFails && attempt === 1 && step === 3) {
        this.received = null;
        this.downloadError = DOWNLOAD_REASON;
        this.revision += 1;
        this.announce();
        return;
      }
      this.received = Math.floor((MODEL_BYTES * step) / DOWNLOAD_STEPS);
      this.revision += 1;
      this.announce();
    }
    this.received = null;
    this.downloadError = null;
    this.modelPresent = true;
    this.revision += 1;
    this.announce();
  }

  /** The core's settle: wait for pending, fail on the first failure, clean up when on, else finish and copy. */
  private settle(): void {
    if (this.slots.some((s) => s.state === 'pending')) return;
    const failed = this.slots.findIndex((s) => s.state === 'failed');
    const slot = this.slots[failed];
    if (slot?.state === 'failed') {
      this.error = partFailed(failed + 1, this.slots.length, slot.reason);
      this.phase = 'failed';
      return;
    }
    const texts = this.slots.map((s) => (s.state === 'heard' ? s.text : null));
    const parts = this.tracks.map((t, i) => ({ ...t, text: texts[i] ?? null }));
    const text = this.meeting ? meetingTranscript(parts) : join(texts);
    if (text !== '' && this.settings.cleanup && !this.meeting) {
      this.cleaning = true;
      void this.cleanup(this.session, text);
      return;
    }
    this.finish(text);
  }

  /** The cleanup job: the mock cleaner answers `text` unchanged, once 'cleanup' is not held. */
  private async cleanup(session: number, text: string): Promise<void> {
    await Promise.resolve();
    await this.gate('cleanup');
    if (session !== this.session || this.phase !== 'transcribing') return;
    this.finish(text);
    this.revision += 1;
    this.announce();
  }

  /** The core's finish: keep the transcript, copy it, and archive it. */
  private finish(text: string): void {
    this.raw = text;
    this.cleaning = false;
    this.text = enforceTerms(text, this.learnedList);
    this.phase = 'finished';
    if (this.text === '') this.notice = NOTHING_HEARD;
    else if (this.meeting) this.notice = MEETING_SAVED;
    else if (this.clipboardFails) this.notice = 'Could not copy to the clipboard: pasteboard unavailable. Use Copy to try again.';
    else {
      this.copied.push(this.text);
      this.notice = COPIED;
    }
    if (this.meeting && this.others === 'silent' && this.othersError === null) this.othersError = OTHERS_SILENT;
    if (this.text !== '') this.archive();
  }

  /** deleteEntries' text: a non-empty JSON array of strings, or the core's BadRequest. */
  private ids(text: string): string[] {
    let parsed: unknown;
    try {
      parsed = JSON.parse(text);
    } catch {
      parsed = null;
    }
    if (!Array.isArray(parsed) || parsed.length === 0 || !parsed.every((id) => typeof id === 'string')) throw new Error(badRequest('deleteEntries'));
    return parsed;
  }

  /**
   * The core's delete_entries, legal in every phase: every id is checked
   * first (one the library does not list refuses the whole delete), the
   * entries the last delete holds go on to the Trash, then each checked id
   * (once) is held for Undo. Any moved: the library revision grows (the core
   * bumps the revision twice: once for the library, once for the action);
   * some refused: the core's PartlyTrashed after the library bump; all
   * refused: its Trash error, nothing bumped.
   */
  private deleteEntries(ids: string[]): void {
    for (const id of ids) this.listed(id);
    const checked = [...new Set(ids)];
    this.commitHeld();
    const moved = checked.filter((id) => id !== this.refuseMove);
    if (moved.length > 0) {
      this.holding = this.entries.filter((e) => moved.includes(e.id));
      this.entries = this.entries.filter((e) => !moved.includes(e.id));
      this.libraryRevision += 1;
      this.revision += 1;
    }
    if (moved.length === 0) throw new Error(trashFailed(MOVE_REFUSED));
    if (moved.length < checked.length) throw new Error(partlyTrashedText(moved.length, checked.length, MOVE_REFUSED));
    this.revision += 1;
  }

  /** The core's commit_held: what the last delete holds goes on to the Trash. */
  private commitHeld(): void {
    for (const e of this.holding) this.trashed.push(`library-trash/${e.id}`);
    this.holding = [];
  }

  /**
   * The core's undo_delete: the held entries come back. (The core also refuses
   * when an id is in the library again, which only a folder made outside the
   * app can cause, so the mock never meets it: its archive skips held ids.)
   */
  private undoDelete(): void {
    if (this.holding.length === 0) throw new Error(NOTHING_TO_UNDO);
    this.entries.push(...this.holding);
    this.holding = [];
    this.libraryRevision += 1;
    this.revision += 2;
  }

  /** The core's finish_delete: the held entries go on to the Trash; the library is unchanged. */
  private finishDelete(): void {
    this.commitHeld();
    this.revision += 1;
  }

  /** The core's clear_old: with trash_after_days on, every expired entry but the shown one goes to the Trash; answers whether any went. */
  private clearOld(): boolean {
    const days = storedTrashAfter(this.settings.trashAfterDays);
    if (days === 0) return false;
    const gone = expiredIds(this.entries, new Date(Date.now()), days).filter((id) => id !== this.shown);
    for (const id of gone) this.trashed.push(`library/${id}`);
    this.entries = this.entries.filter((e) => !gone.includes(e.id));
    return gone.length > 0;
  }

  /** The core's request parsing: `text` must be a JSON object with exactly `keys`, each a string. */
  private request(action: Action, text: string, keys: readonly [string, string]): [string, string] {
    let parsed: unknown;
    try {
      parsed = JSON.parse(text);
    } catch {
      throw new Error(badRequest(action));
    }
    const fields = typeof parsed === 'object' && parsed !== null && !Array.isArray(parsed) ? (parsed as Record<string, unknown>) : {};
    const exact = Object.keys(fields).sort().join() === [...keys].sort().join();
    if (!exact || !keys.every((k) => typeof fields[k] === 'string')) throw new Error(badRequest(action));
    return keys.map((k) => fields[k]) as [string, string];
  }

  /** The library entry `id`, or the core's NotInLibrary. */
  private listed(id: string): MockEntry {
    const entry = this.entries.find((e) => e.id === id);
    if (entry === undefined) throw new Error(NOT_IN_LIBRARY);
    return entry;
  }

  /** The core's renameEntry, legal in every phase: the name on one line replaces the summary for good; the library revision grows. */
  private renameEntry(text: string): void {
    const [id, name] = this.request('renameEntry', text, ['id', 'name']);
    const clean = collapse(name);
    if (clean === '') throw new Error(EMPTY_NAME);
    const entry = this.listed(id);
    entry.summary = clean;
    entry.named = true;
    entry.excerpt = false;
    this.libraryRevision += 1;
    this.revision += 2;
  }

  /** The core's exportEntry, legal in every phase: the entry's Markdown to an absolute .md path; the library is untouched. */
  private exportEntry(text: string): void {
    const [id, path] = this.request('exportEntry', text, ['id', 'path']);
    if (!path.startsWith('/') || !path.toLowerCase().endsWith('.md')) throw new Error(EXPORT_PATH);
    const entry = this.listed(id);
    const markdown = entry.notes === null ? entryMarkdown(entry.summary, entry.transcript) : meetingMarkdown(entry.summary, entry.notes, entry.transcript);
    this.exported.push({ path, markdown });
    this.revision += 1;
  }

  /** The core's revealEntry, legal in every phase: shows library/<id> in the Finder. */
  private revealEntry(id: string): void {
    this.listed(id);
    this.revealed.push(`library/${id}`);
    this.revision += 1;
  }

  /** The core's archive: a new entry titled by the session's start, with the excerpt; then the summary. */
  private archive(): void {
    const t = title(new Date(this.started ?? Date.now()));
    const base = baseId(t);
    let id = base;
    // Like the core, an id held for Undo counts as taken.
    const taken = (candidate: string): boolean => [...this.entries, ...this.holding].some((e) => e.id === candidate);
    for (let n = 2; taken(id); n++) id = `${base}-${String(n)}`;
    // Like the core, raw text is kept only when the learned spellings changed what Whisper heard.
    const whisper = this.raw !== null && this.raw !== this.text ? this.raw : null;
    const kind = this.meeting ? 'meeting' : 'dictation';
    this.entries.push({ id, title: t, summary: excerpt(this.text), audio: 'audio.wav', raw: false, kind, notes: null, transcript: this.text, whisper, excerpt: true });
    this.archived = id;
    this.libraryRevision += 1;
    this.revision += 1;
    if (this.settings.summaries) void this.summarize(id);
    if (this.meeting && this.redo !== null) this.notice = `${MEETING_SAVED} ${NOTES_LATER}`;
    else if (this.meeting) {
      this.notice = SAVED_WRITING;
      this.notesJob(this.startRedo(id, this.text, null, WRITING_NOTES));
    }
    if (this.clearOld()) {
      this.libraryRevision += 1;
      this.revision += 1;
    }
  }

  /** The summary job: off the transcription path, keyed by id. */
  private async summarize(id: string): Promise<void> {
    await Promise.resolve();
    await this.gate('summarize');
    const entry = this.entries.find((e) => e.id === id);
    if (this.ollamaDown || entry === undefined || entry.named === true) return;
    entry.summary = MOCK_SUMMARY;
    entry.excerpt = false;
    this.libraryRevision += 1;
    this.revision += 1;
    this.announce();
  }
}
