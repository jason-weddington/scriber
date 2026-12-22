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
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { open } from '@tauri-apps/plugin-dialog';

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
import { Mock } from './mock';
import type {
  Action,
  InputDevices,
  LibraryEntry,
  Settings,
  Snapshot,
  SpeechModelsInfo,
  UpdaterAction,
  UpdaterSnapshot,
} from './types';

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

/** The event src-tauri emits when the Mac updater snapshot changes (UPDATER_EVENT in lib.rs). */
export const UPDATER_EVENT = 'updater-changed';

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
        settingsGet,
        speechModels,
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
        updaterState,
        updaterAct,
        onUpdaterChanged,
        shortcutsCapture,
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

/** The recording library, newest first. */
export async function libraryList(): Promise<LibraryEntry[]> {
  if (import.meta.env.VITE_SCRIBER_BACKEND === 'web') return web().libraryList();
  if (!underTauri()) return mock().libraryList();
  return invoke<LibraryEntry[]>('library_list');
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

/** The speech model catalog and verified installed model IDs. */
export async function speechModels(): Promise<SpeechModelsInfo> {
  if (import.meta.env.VITE_SCRIBER_BACKEND === 'web') return web().speechModels();
  if (!underTauri()) return mock().speechModels();
  return invoke<SpeechModelsInfo>('speech_models');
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

/** Puts every setting back to its default in one save; resolves to what was saved. Mac app only. */
export async function settingsReset(): Promise<Settings> {
  if (import.meta.env.VITE_SCRIBER_BACKEND === 'web') throw new Error('Reset to defaults is only in the Mac app.');
  if (!underTauri()) return mock().settingsReset();
  return invoke<Settings>('settings_reset');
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

/** Silently checks whether macOS allows Scriber to post paste events. */
export async function accessibilityStatus(): Promise<boolean> {
  if (import.meta.env.VITE_SCRIBER_BACKEND === 'web') return false;
  if (!underTauri()) return mock().accessibilityStatus();
  return invoke<boolean>('accessibility_status');
}

/** Explicitly requests paste access and opens the macOS Accessibility pane. */
export async function accessibilityOpen(): Promise<void> {
  if (import.meta.env.VITE_SCRIBER_BACKEND === 'web') return;
  if (!underTauri()) return mock().accessibilityOpen();
  return invoke<undefined>('accessibility_open');
}

/** Turns the global shortcuts off (`true`) while Settings captures a new one, and back on (`false`). */
export async function shortcutsCapture(active: boolean): Promise<void> {
  if (import.meta.env.VITE_SCRIBER_BACKEND === 'web') return;
  if (!underTauri()) return mock().shortcutsCapture(active);
  return invoke<undefined>('shortcuts_capture', { active });
}

/** The Mac updater envelope (`status` and retained `offer`). Inert `unconfigured` on Web. */
export async function updaterState(): Promise<UpdaterSnapshot> {
  if (import.meta.env.VITE_SCRIBER_BACKEND === 'web') {
    return Promise.resolve({ status: { status: 'unconfigured' }, offer: null });
  }
  if (!underTauri()) return mock().updaterState();
  return invoke<UpdaterSnapshot>('updater_state');
}

/** Sends one explicit Mac updater action (`check`, `download`, `install`). Inert `unconfigured` on Web. */
export async function updaterAct(action: UpdaterAction): Promise<UpdaterSnapshot> {
  if (import.meta.env.VITE_SCRIBER_BACKEND === 'web') {
    return Promise.resolve({ status: { status: 'unconfigured' }, offer: null });
  }
  if (!underTauri()) return mock().updaterAct(action);
  return invoke<UpdaterSnapshot>('updater_act', { action });
}

/** Subscribes to Mac updater snapshot changes. Inert no-op unsubscribe on Web. */
export async function onUpdaterChanged(cb: (snapshot: UpdaterSnapshot) => void): Promise<() => void> {
  if (import.meta.env.VITE_SCRIBER_BACKEND === 'web') {
    return Promise.resolve(() => undefined);
  }
  if (!underTauri()) return Promise.resolve(mock().onUpdaterChanged(cb));
  return listen<UpdaterSnapshot>(UPDATER_EVENT, (e) => {
    cb(e.payload);
  });
}
