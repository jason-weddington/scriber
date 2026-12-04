// The bridge is the ONLY file that imports Tauri (scripts/check-architecture.sh
// and the eslint config both enforce it). Everything else in the frontend
// talks to the Rust core through the functions here, so the seam between the
// webview and the core has a single address. The command names, argument
// shapes and events are the "Bridge contract" in docs/design.md, and
// tests/e2e/contract.spec.ts checks them against src-tauri/src/lib.rs.
//
// In the web build (VITE_SCRIBER_BACKEND=web) every function delegates to the
// WebSocket backend in bridge-web.ts and <html> carries data-bridge="web" (the
// mock is tree-shaken out of that bundle). Otherwise, outside Tauri (a plain
// browser, Playwright) every function is answered by the deterministic mock in
// mock.ts, which identifies itself: <html> carries data-bridge="mock" and the
// version reads 0.0.0-mock. A green browser test can therefore never be read
// as proof that the Tauri path works.
import { getVersion } from '@tauri-apps/api/app';
import { convertFileSrc, invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { appDataDir, join } from '@tauri-apps/api/path';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { open, save } from '@tauri-apps/plugin-dialog';

import scowlWords from '../../../../crates/scriber-engine/data/scowl-en-60.txt?raw';

import {
  INITIAL_WEB_UI_STATE,
  normalizeOrigin,
  projectWebSnapshot,
  WebBridge,
  WebCopyError,
  type WebAttemptFailureCode,
  type WebAttemptReason,
  type WebConnectDecision,
  type WebConnectionAttempt,
  type WebConnectionConfig,
  type WebUiState,
} from './bridge-web';
import { editRequest, exportFileName, exportRequest, renameRequest, termAddRequest, termRemoveRequest } from './format';
import { Mock } from './mock';
import type { Action, InputDevices, LibraryEntry, Settings, Snapshot, TermList } from './types';

export { INITIAL_WEB_UI_STATE, projectWebSnapshot, WebCopyError };
export type {
  WebAttemptFailureCode,
  WebAttemptReason,
  WebConnectDecision,
  WebConnectionAttempt,
  WebConnectionConfig,
  WebUiState,
};

/** The event src-tauri emits when a job changes the snapshot (DICTATION_EVENT in lib.rs). */
export const DICTATION_EVENT = 'dictation-changed';

/** The event src-tauri emits with the input level while recording (LEVEL_EVENT in lib.rs). */
export const LEVEL_EVENT = 'dictation-level';

/** The event src-tauri emits with the system audio's level while a meeting records (scriber_engine::OTHERS_LEVEL_EVENT, emitted in lib.rs). */
export const OTHERS_LEVEL_EVENT = 'dictation-others-level';

/** True inside the Tauri webview rather than a plain browser. */
export function underTauri(): boolean {
  return '__TAURI_INTERNALS__' in window;
}

/** True when built with VITE_SCRIBER_BACKEND=web. */
export function isWebBackend(): boolean {
  return import.meta.env.VITE_SCRIBER_BACKEND === 'web';
}

let mockInstance: Mock | null = null;
let webInstance: WebBridge | null = null;

function mock(): Mock {
  if (mockInstance === null) {
    mockInstance = new Mock(location.search, scowlWords);
    window.__mockBridge = mockInstance.handle;
    document.documentElement.dataset.bridge = 'mock';
  }
  return mockInstance;
}

function web(): WebBridge {
  webInstance ??= new WebBridge();
  return webInstance;
}

/** Updates the web server endpoint and token (stored with in-memory fallback) and immediately rebinds. */
export function configureWebConnection(config: WebConnectionConfig): void {
  if (import.meta.env.VITE_SCRIBER_BACKEND === 'web') web().configureConnection(config);
}

/** Explicitly retries the web connection (used by Try again after an auth refusal or disconnect). */
export function retryWebConnection(): void {
  if (import.meta.env.VITE_SCRIBER_BACKEND === 'web') web().retryConnection();
}

/** Subscribes to authenticated web rebinds (for refreshing session, settings, version and library). */
export function onWebRebind(cb: (generation: number) => void): void {
  if (import.meta.env.VITE_SCRIBER_BACKEND === 'web') web().onRebind(cb);
}

/** Subscribes to projected web clipboard, former-owner reconnect and connection attempt state. */
export function onWebUiStateChanged(cb: (state: WebUiState) => void): void {
  if (import.meta.env.VITE_SCRIBER_BACKEND === 'web') web().onUiStateChanged(cb);
}

/** Records a sanitized, bounded Connect UI decision observation for built-web tests. */
export function observeWebConnectDecision(decision: WebConnectDecision): void {
  if (import.meta.env.VITE_SCRIBER_BACKEND === 'web') web().observeConnectDecision(decision);
}

/** Marks <html> with the backend in use, so a test or a person can tell. */
export function identify(): void {
  if (import.meta.env.VITE_SCRIBER_BACKEND === 'web') {
    if (window.__scriberWebTest !== undefined) {
      window.__scriberWebTest.bridge = {
        appVersion,
        dictationState,
        act,
        libraryList,
        libraryGet,
        libraryCopy,
        libraryAudio,
        settingsGet,
        ollamaModels,
        inputDevices,
        settingsSet,
        vocabularyOpen,
        learnedVocabularyOpen,
        pickVocabularyFile,
        pickModelFolder,
        onDictationChanged,
        windowFullscreen,
        onFullscreenChanged,
        onLevel,
        configureWebConnection,
        retryWebConnection,
        normalizeOrigin,
      };
    }
    web().identify();
  } else if (underTauri()) {
    document.documentElement.dataset.bridge = 'tauri';
  } else {
    mock();
  }
}

/** A command failure as one readable sentence (Tauri rejects with a bare string). */
export function errorText(e: unknown): string {
  if (e instanceof Error) return e.message;
  return typeof e === 'string' ? e : JSON.stringify(e);
}

/** The app's version, from its manifest. */
export async function appVersion(): Promise<string> {
  if (import.meta.env.VITE_SCRIBER_BACKEND === 'web') return web().appVersion();
  if (!underTauri()) return mock().version();
  return getVersion();
}

/** The session as it stands. */
export async function dictationState(): Promise<Snapshot> {
  if (import.meta.env.VITE_SCRIBER_BACKEND === 'web') return web().dictationState();
  if (!underTauri()) return mock().state();
  return invoke<Snapshot>('dictation_state');
}

/** One user action. `text` is the edited transcript for `copy`, ignored otherwise. */
export async function act(action: Action, text = ''): Promise<Snapshot> {
  if (import.meta.env.VITE_SCRIBER_BACKEND === 'web') return web().act(action, text);
  if (!underTauri()) return mock().act(action, text);
  return invoke<Snapshot>('dictation_act', { action, text });
}

/**
 * Moves library entry `id` to the Trash: `dictation_act` with `deleteEntry`
 * and the id as its text. Answers with the snapshot, whose `libraryRevision`
 * has grown so the drawer lists the library again.
 */
export async function libraryDelete(id: string): Promise<Snapshot> {
  return act('deleteEntry', id);
}

/**
 * Moves the library entries `ids` to the Trash together: `dictation_act` with
 * `deleteEntries` and the ids as a JSON array. The core checks every id before
 * any moves; when only some move it rejects with "Moved N of M to the Trash: …"
 * (and the library has still changed).
 */
export async function libraryDeleteMany(ids: string[]): Promise<Snapshot> {
  return act('deleteEntries', JSON.stringify(ids));
}

/** Undo of the last move to the Trash: `dictation_act` with `undoDelete`; the entries are back in the library. */
export async function libraryUndoDelete(): Promise<Snapshot> {
  return act('undoDelete');
}

/** The Undo lapsed: `dictation_act` with `finishDelete`, so the entries the last delete holds go on to the Trash. */
export async function libraryFinishDelete(): Promise<Snapshot> {
  return act('finishDelete');
}

/** Tells the core which entry the window shows (`''`: none), so the automatic clearing never moves it: `dictation_act` with `showEntry`. */
export async function libraryShow(id: string): Promise<Snapshot> {
  return act('showEntry', id);
}

/**
 * Names library entry `id` `name`: `dictation_act` with `renameEntry` and an
 * EntryRename as JSON. The name (on one line) replaces the entry's summary
 * for good; the snapshot's `libraryRevision` has grown.
 */
export async function libraryRename(id: string, name: string): Promise<Snapshot> {
  return act('renameEntry', renameRequest(id, name));
}

/**
 * Export…: the native save panel, suggesting `<name>.md` (exportFileName),
 * then `dictation_act` with `exportEntry` and an EntryExport as JSON, so the
 * core writes the entry's Markdown there. Resolves to the path written, or
 * null when the panel was cancelled. In the web build there is no save panel
 * and the server must not write to its own disk: the browser downloads the
 * Markdown instead, and this resolves to the file name.
 */
export async function libraryExport(id: string, name: string): Promise<string | null> {
  const file = exportFileName(name);
  if (import.meta.env.VITE_SCRIBER_BACKEND === 'web') return web().libraryExport(id, name, file);
  const path = underTauri() ? await save({ defaultPath: file, filters: [{ name: 'Markdown', extensions: ['md'] }] }) : await mock().pickExportFile(file);
  if (path === null) return null;
  await act('exportEntry', exportRequest(id, path));
  return path;
}

/**
 * Saves library entry `id`'s transcript as edited (`text`, the whole of it):
 * `dictation_act` with `editEntry` and an EntryEdit as JSON. The core writes
 * it atomically, keeps the text before the first edit in transcript.raw.txt,
 * learns from the edit like Copy, and says so in the snapshot's entryStatus.
 */
export async function libraryEdit(id: string, text: string): Promise<Snapshot> {
  return act('editEntry', editRequest(id, text));
}

/** Clean up again with local AI: `dictation_act` with `cleanEntry` and the id; the snapshot's entryStatus follows the background job. */
export async function libraryCleanAgain(id: string): Promise<Snapshot> {
  return act('cleanEntry', id);
}

/** Transcribe again: `dictation_act` with `transcribeEntry` and the id; Whisper hears the entry's kept audio again (then cleanup, when on). */
export async function libraryTranscribeAgain(id: string): Promise<Snapshot> {
  return act('transcribeEntry', id);
}

/** Show changes: `dictation_act` with `showChanges` and an entry's id, `session` (SESSION_CHANGES) or '' for none; the snapshot's changes then follow the texts. */
export async function showChanges(target: string): Promise<Snapshot> {
  return act('showChanges', target);
}

/** Manage vocabulary…: `dictation_act` with `openVocabulary`; the snapshot's vocabularyView then carries both lists, read again after every action, until vocabularyHide. */
export async function vocabularyShow(): Promise<Snapshot> {
  return act('openVocabulary');
}

/** The vocabulary editor closed: `dictation_act` with `closeVocabulary`; the snapshot's vocabularyView is null again. */
export async function vocabularyHide(): Promise<Snapshot> {
  return act('closeVocabulary');
}

/** Add term: `dictation_act` with `addTerm` and a TermAdd as JSON; the core checks it, appends the line (or puts a learned term first) and writes the file atomically. */
export async function termAdd(list: TermList, term: string, spoken: string): Promise<Snapshot> {
  return act('addTerm', termAddRequest(list, term, spoken));
}

/** Remove: `dictation_act` with `removeTerm` and a TermRemove as JSON; only that term's line leaves the file. */
export async function termRemove(list: TermList, term: string): Promise<Snapshot> {
  return act('removeTerm', termRemoveRequest(list, term));
}

/** Move to vocabulary: `dictation_act` with `promoteTerm` and the learned term; it joins the glossary and leaves the learned list. */
export async function termPromote(term: string): Promise<Snapshot> {
  return act('promoteTerm', term);
}

/** Open System Settings…: `dictation_act` with `openAccessibility`, so System Settings shows its Accessibility pane, where the user lets Scriber paste. Not offered in the web build (the server refuses it). */
export async function accessibilityOpen(): Promise<Snapshot> {
  return act('openAccessibility');
}

/** Record meeting: `dictation_act` with `recordMeeting`, Record from ready with the Mac's system audio (the others on a call) as a second track. Not offered in the web build (the server refuses it). */
export async function meetingRecord(): Promise<Snapshot> {
  return act('recordMeeting');
}

/** Write notes again: `dictation_act` with `writeNotes` and a meeting entry's id; the notes are written as a job, and the snapshot's entryStatus says how it went. */
export async function notesWrite(id: string): Promise<Snapshot> {
  return act('writeNotes', id);
}

/** Copy notes: `dictation_act` with `copyNotes` and a meeting entry's id, so its notes land on the clipboard. Not offered in the web build (the server refuses it). */
export async function notesCopy(id: string): Promise<Snapshot> {
  return act('copyNotes', id);
}

/** `dictation_act` with `openAudioCapture`, so System Settings shows Privacy & Security, Screen & System Audio Recording, where the user lets Scriber hear other apps. Not offered in the web build (the server refuses it). */
export async function audioCaptureOpen(): Promise<Snapshot> {
  return act('openAudioCapture');
}

/** Reveal in Finder: `dictation_act` with `revealEntry` and the id as text, so the Finder shows the entry's folder. Not offered in the web build (the server refuses it). */
export async function libraryReveal(id: string): Promise<Snapshot> {
  return act('revealEntry', id);
}

/**
 * Where the webview reads library entry `entry`'s audio: its file
 * (`entry.audio`, from the core's list) in `library/<id>/` of the app data
 * folder, through Tauri's asset protocol. tauri.conf.json scopes that
 * protocol to `$APPDATA/library/<id>/audio.wav` and `audio.m4a`, and the
 * CSP's `media-src` allows nothing else. Null when the entry keeps no audio.
 * The web build shows no player and never asks (docs/design-web.md).
 */
export async function libraryAudio(entry: LibraryEntry): Promise<string | null> {
  if (import.meta.env.VITE_SCRIBER_BACKEND === 'web' || entry.audio === null) return null;
  if (!underTauri()) return mock().libraryAudio(entry.id);
  return convertFileSrc(await join(await appDataDir(), 'library', entry.id, entry.audio));
}

/** The recording library, newest first: only the entries whose summary or transcript contains `query` (any case) unless it is blank. */
export async function libraryList(query = ''): Promise<LibraryEntry[]> {
  if (import.meta.env.VITE_SCRIBER_BACKEND === 'web') return web().libraryList(query);
  if (!underTauri()) return mock().libraryList(query);
  return invoke<LibraryEntry[]>('library_list', { query });
}

/** One library entry's transcript. */
export async function libraryGet(id: string): Promise<string> {
  if (import.meta.env.VITE_SCRIBER_BACKEND === 'web') return web().libraryGet(id);
  if (!underTauri()) return mock().libraryGet(id);
  return invoke<string>('library_get', { id });
}

/** Puts one library entry's transcript on the clipboard. */
export async function libraryCopy(id: string): Promise<void> {
  if (import.meta.env.VITE_SCRIBER_BACKEND === 'web') return web().libraryCopy(id);
  if (!underTauri()) return mock().libraryCopy(id);
  return invoke<undefined>('library_copy', { id });
}

/** The user's settings. */
export async function settingsGet(): Promise<Settings> {
  if (import.meta.env.VITE_SCRIBER_BACKEND === 'web') return web().settingsGet();
  if (!underTauri()) return mock().settingsGet();
  return invoke<Settings>('settings_get');
}

/** The installed Ollama models' names, sorted; rejects when Ollama cannot be reached. */
export async function ollamaModels(): Promise<string[]> {
  if (import.meta.env.VITE_SCRIBER_BACKEND === 'web') return web().ollamaModels();
  if (!underTauri()) return mock().ollamaModels();
  return invoke<string[]>('ollama_models');
}

/** The Mac's default input device and every other one, by name; rejects when they cannot be listed. */
export async function inputDevices(): Promise<InputDevices> {
  if (import.meta.env.VITE_SCRIBER_BACKEND === 'web') return web().inputDevices();
  if (!underTauri()) return mock().inputDevices();
  return invoke<InputDevices>('input_devices');
}

/** Saves the user's settings; resolves to what was saved. */
export async function settingsSet(settings: Settings): Promise<Settings> {
  if (import.meta.env.VITE_SCRIBER_BACKEND === 'web') return web().settingsSet(settings);
  if (!underTauri()) return mock().settingsSet(settings);
  return invoke<Settings>('settings_set', { settings });
}

/** Opens the glossary in the default text editor, creating it empty first. */
export async function vocabularyOpen(): Promise<void> {
  if (import.meta.env.VITE_SCRIBER_BACKEND === 'web') return web().vocabularyOpen();
  if (!underTauri()) return mock().vocabularyOpen();
  return invoke<undefined>('vocabulary_open');
}

/** Opens the learned list in the default text editor, creating it empty first. */
export async function learnedVocabularyOpen(): Promise<void> {
  if (import.meta.env.VITE_SCRIBER_BACKEND === 'web') return web().learnedVocabularyOpen();
  if (!underTauri()) return mock().learnedVocabularyOpen();
  return invoke<undefined>('learned_vocabulary_open');
}

/** The native open panel for a glossary file, starting at `current`; null when cancelled. */
export async function pickVocabularyFile(current: string): Promise<string | null> {
  if (import.meta.env.VITE_SCRIBER_BACKEND === 'web') return web().pickVocabularyFile();
  if (!underTauri()) return mock().pickVocabularyFile(current);
  const r = await open({ multiple: false, directory: false, defaultPath: current, filters: [{ name: 'Text', extensions: ['txt'] }] });
  return typeof r === 'string' ? r : null;
}

/** The native open panel for the speech model's folder, starting at `current`; null when cancelled. */
export async function pickModelFolder(current: string): Promise<string | null> {
  if (import.meta.env.VITE_SCRIBER_BACKEND === 'web') return web().pickModelFolder();
  if (!underTauri()) return mock().pickModelFolder(current);
  const r = await open({ multiple: false, directory: true, defaultPath: current });
  return typeof r === 'string' ? r : null;
}

/** Subscribes to background changes (a segment transcribed, the model's download). Resolves to the unsubscribe function. */
export async function onDictationChanged(cb: (snapshot: Snapshot) => void): Promise<() => void> {
  if (import.meta.env.VITE_SCRIBER_BACKEND === 'web') return Promise.resolve(web().onDictationChanged(cb));
  if (!underTauri()) return mock().onChange(cb);
  return listen<Snapshot>(DICTATION_EVENT, (e) => {
    cb(e.payload);
  });
}

/** Whether the window is in full screen (the traffic lights are then outside it). */
export async function windowFullscreen(): Promise<boolean> {
  if (import.meta.env.VITE_SCRIBER_BACKEND === 'web') return web().windowFullscreen();
  if (!underTauri()) return mock().fullscreen();
  return getCurrentWindow().isFullscreen();
}

/**
 * Subscribes to full-screen changes. Tauri 2 has no such event, so each resize re-reads the
 * state; only the latest read's answer is kept (the read is async), and a failed read keeps
 * the last known state. Resolves to the unsubscribe function.
 */
export async function onFullscreenChanged(cb: (on: boolean) => void): Promise<() => void> {
  if (import.meta.env.VITE_SCRIBER_BACKEND === 'web') return Promise.resolve(web().onFullscreenChanged());
  if (!underTauri()) return mock().onFullscreen(cb);
  const win = getCurrentWindow();
  let reads = 0;
  return win.onResized(() => {
    reads += 1;
    const mine = reads;
    win.isFullscreen().then(
      (on) => {
        if (mine === reads) cb(on);
      },
      () => undefined,
    );
  });
}

/** Subscribes to the input level (0 to 1, about 20 a second) while recording. Resolves to the unsubscribe function. */
export async function onLevel(cb: (level: number) => void): Promise<() => void> {
  if (import.meta.env.VITE_SCRIBER_BACKEND === 'web') return Promise.resolve(web().onLevel(cb));
  if (!underTauri()) return mock().onLevel(cb);
  return listen<number>(LEVEL_EVENT, (e) => {
    cb(e.payload);
  });
}

/**
 * Subscribes to the system audio's level (0 to 1, about 20 a second) while a
 * meeting records and the system audio captures: the others on the call.
 * Never called back in the web build (the server has no system audio and
 * never sends the event). Resolves to the unsubscribe function.
 */
export async function onOthersLevel(cb: (level: number) => void): Promise<() => void> {
  if (import.meta.env.VITE_SCRIBER_BACKEND === 'web') return Promise.resolve(() => undefined);
  if (!underTauri()) return mock().onOthersLevel(cb);
  return listen<number>(OTHERS_LEVEL_EVENT, (e) => {
    cb(e.payload);
  });
}
