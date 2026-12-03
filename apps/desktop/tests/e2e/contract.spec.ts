import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';

import { expect, test } from './fixtures';

import { open } from './helpers';

// The packaged app talks to Rust through bridge.ts's invoke and listen calls,
// which no browser run exercises (they answer from the mock). This stubs
// Tauri's internals in the page, calls every bridge function, and checks the
// command names and argument keys it sent against the #[tauri::command]
// signatures in src-tauri/src/lib.rs, which it reads as text. A command
// renamed, an argument added or an event renamed on one side fails here.
// The meeting's system-audio level event is named in the engine
// (scriber_engine::OTHERS_LEVEL_EVENT, which other apps share) and only
// emitted by lib.rs, so its name is read from the engine's lib.rs, and
// lib.rs is checked to import it from there and emit it for Event::OthersLevel.

const LIB_RS = resolve(process.cwd(), 'src-tauri/src/lib.rs');
const ENGINE_RS = resolve(process.cwd(), '../../crates/scriber-engine/src/lib.rs');

function camel(snake: string): string {
  return snake.replace(/_([a-z])/g, (_, c: string) => c.toUpperCase());
}

/** Splits a Rust parameter list on the commas that are not inside <...>. */
function splitParams(list: string): string[] {
  const out: string[] = [];
  let depth = 0;
  let cur = '';
  for (const ch of list) {
    if (ch === '<') depth++;
    if (ch === '>') depth--;
    if (ch === ',' && depth === 0) {
      out.push(cur);
      cur = '';
    } else {
      cur += ch;
    }
  }
  out.push(cur);
  return out.map((p) => p.trim()).filter(Boolean);
}

/** Arguments Tauri injects itself; the webview never sends them. */
const INJECTED = /:\s*(State\s*<|AppHandle\b|Window\b|WebviewWindow\b)/;

/** command name -> the argument keys the webview must send (Tauri camel-cases them). */
function rustCommands(src: string): Map<string, string[]> {
  const commands = new Map<string, string[]>();
  const re = /#\[tauri::command\]\s*(?:#\[[^\]]*\]\s*)*pub(?:\(crate\))?\s+(?:async\s+)?fn\s+(\w+)\s*\(([\s\S]*?)\)\s*(?:->[^{]*)?\{/g;
  for (const m of src.matchAll(re)) {
    const [, name = '', params = ''] = m;
    const keys = splitParams(params)
      .filter((p) => !INJECTED.test(p))
      .map((p) => camel(p.split(':')[0]?.trim() ?? ''))
      .sort();
    commands.set(name, keys);
  }
  return commands;
}

function registered(src: string): string[] {
  const block = /generate_handler!\[([\s\S]*?)\]/.exec(src)?.[1] ?? '';
  return [...block.matchAll(/commands::(\w+)/g)].map((m) => m[1] ?? '').sort();
}

function constant(src: string, name: string): string {
  const m = new RegExp(`pub const ${name}: &str = "([^"]+)";`).exec(src);
  if (!m?.[1]) throw new Error(`${name} not found`);
  return m[1];
}

interface Call {
  fn: string;
  args: unknown[];
  command: string;
  sent: Record<string, unknown>;
}

// Each bridge function that invokes a command, with sample arguments, and what it must send.
const CALLS: Call[] = [
  { fn: 'dictationState', args: [], command: 'dictation_state', sent: {} },
  { fn: 'act', args: ['pause'], command: 'dictation_act', sent: { action: 'pause', text: '' } },
  { fn: 'act', args: ['copy', 'Edited.'], command: 'dictation_act', sent: { action: 'copy', text: 'Edited.' } },
  { fn: 'act', args: ['accept', 'Edited.'], command: 'dictation_act', sent: { action: 'accept', text: 'Edited.' } },
  { fn: 'act', args: ['downloadModel'], command: 'dictation_act', sent: { action: 'downloadModel', text: '' } },
  { fn: 'act', args: ['undoLearn'], command: 'dictation_act', sent: { action: 'undoLearn', text: '' } },
  { fn: 'libraryList', args: [], command: 'library_list', sent: { query: '' } },
  { fn: 'libraryList', args: ['budget'], command: 'library_list', sent: { query: 'budget' } },
  { fn: 'libraryGet', args: ['20261026-140309'], command: 'library_get', sent: { id: '20261026-140309' } },
  { fn: 'libraryCopy', args: ['20261026-140309'], command: 'library_copy', sent: { id: '20261026-140309' } },
  { fn: 'libraryDelete', args: ['20261026-140309'], command: 'dictation_act', sent: { action: 'deleteEntry', text: '20261026-140309' } },
  {
    fn: 'libraryDeleteMany',
    args: [['20261026-140309', '20261026-150000']],
    command: 'dictation_act',
    sent: { action: 'deleteEntries', text: '["20261026-140309","20261026-150000"]' },
  },
  { fn: 'libraryUndoDelete', args: [], command: 'dictation_act', sent: { action: 'undoDelete', text: '' } },
  { fn: 'libraryFinishDelete', args: [], command: 'dictation_act', sent: { action: 'finishDelete', text: '' } },
  { fn: 'libraryShow', args: ['20261026-140309'], command: 'dictation_act', sent: { action: 'showEntry', text: '20261026-140309' } },
  { fn: 'libraryRename', args: ['20261026-140309', 'Board notes'], command: 'dictation_act', sent: { action: 'renameEntry', text: '{"id":"20261026-140309","name":"Board notes"}' } },
  // The stubbed save panel answers SAVED; the core then writes there.
  { fn: 'libraryExport', args: ['20261026-140309', 'Board: notes.'], command: 'dictation_act', sent: { action: 'exportEntry', text: '{"id":"20261026-140309","path":"/saved/Board notes.md"}' } },
  { fn: 'libraryReveal', args: ['20261026-140309'], command: 'dictation_act', sent: { action: 'revealEntry', text: '20261026-140309' } },
  { fn: 'accessibilityOpen', args: [], command: 'dictation_act', sent: { action: 'openAccessibility', text: '' } },
  { fn: 'meetingRecord', args: [], command: 'dictation_act', sent: { action: 'recordMeeting', text: '' } },
  { fn: 'notesWrite', args: ['20261026-140309'], command: 'dictation_act', sent: { action: 'writeNotes', text: '20261026-140309' } },
  { fn: 'notesCopy', args: ['20261026-140309'], command: 'dictation_act', sent: { action: 'copyNotes', text: '20261026-140309' } },
  { fn: 'audioCaptureOpen', args: [], command: 'dictation_act', sent: { action: 'openAudioCapture', text: '' } },
  { fn: 'libraryEdit', args: ['20261026-140309', 'Edited.\n\nText.'], command: 'dictation_act', sent: { action: 'editEntry', text: '{"id":"20261026-140309","text":"Edited.\\n\\nText."}' } },
  { fn: 'libraryCleanAgain', args: ['20261026-140309'], command: 'dictation_act', sent: { action: 'cleanEntry', text: '20261026-140309' } },
  { fn: 'libraryTranscribeAgain', args: ['20261026-140309'], command: 'dictation_act', sent: { action: 'transcribeEntry', text: '20261026-140309' } },
  { fn: 'showChanges', args: ['session'], command: 'dictation_act', sent: { action: 'showChanges', text: 'session' } },
  { fn: 'showChanges', args: [''], command: 'dictation_act', sent: { action: 'showChanges', text: '' } },
  { fn: 'vocabularyShow', args: [], command: 'dictation_act', sent: { action: 'openVocabulary', text: '' } },
  { fn: 'vocabularyHide', args: [], command: 'dictation_act', sent: { action: 'closeVocabulary', text: '' } },
  { fn: 'termAdd', args: ['vocabulary', 'SQL', 'sequel'], command: 'dictation_act', sent: { action: 'addTerm', text: '{"list":"vocabulary","term":"SQL","spoken":"sequel"}' } },
  { fn: 'termRemove', args: ['learned', 'tightbeam'], command: 'dictation_act', sent: { action: 'removeTerm', text: '{"list":"learned","term":"tightbeam"}' } },
  { fn: 'termPromote', args: ['tightbeam'], command: 'dictation_act', sent: { action: 'promoteTerm', text: 'tightbeam' } },
  { fn: 'settingsGet', args: [], command: 'settings_get', sent: {} },
  {
    fn: 'settingsSet',
    args: [{ summaries: false, libraryOpen: true, vocabulary: '/data/vocabulary.txt', cleanup: true, summaryModel: 'gemma3:4b', cleanupModel: 'qwen3.8:27b-mlx', libraryWidth: 300, inputDevice: 'AirPods Pro', silenceSplitMs: 2500, keepSegments: true, learnedVocabulary: '/data/learned.txt', modelFolder: '/data/models', toggleShortcut: 'Opt+Cmd+D', pauseShortcut: 'Opt+Cmd+P', copySound: true, trashAfterDays: 0, pasteIntoApp: false, pastePermission: false, cleanupBackend: 'claude', meetingConsent: true }],
    command: 'settings_set',
    sent: { settings: { summaries: false, libraryOpen: true, vocabulary: '/data/vocabulary.txt', cleanup: true, summaryModel: 'gemma3:4b', cleanupModel: 'qwen3.8:27b-mlx', libraryWidth: 300, inputDevice: 'AirPods Pro', silenceSplitMs: 2500, keepSegments: true, learnedVocabulary: '/data/learned.txt', modelFolder: '/data/models', toggleShortcut: 'Opt+Cmd+D', pauseShortcut: 'Opt+Cmd+P', copySound: true, trashAfterDays: 0, pasteIntoApp: false, pastePermission: false, cleanupBackend: 'claude', meetingConsent: true } },
  },
  { fn: 'vocabularyOpen', args: [], command: 'vocabulary_open', sent: {} },
  { fn: 'learnedVocabularyOpen', args: [], command: 'learned_vocabulary_open', sent: {} },
  { fn: 'ollamaModels', args: [], command: 'ollama_models', sent: {} },
  { fn: 'inputDevices', args: [], command: 'input_devices', sent: {} },
];

const SNAPSHOT = {
  revision: 3,
  phase: 'paused',
  recordedMs: 1500,
  segments: 1,
  pending: 1,
  text: '',
  error: null,
  notice: null,
  modelError: null,
  download: null,
  libraryRevision: 0,
  microphone: null,
  learned: [],
  partial: '',
  rawText: null,
  postProcessing: false,
  entryStatus: null,
  changes: null,
  vocabularyView: null,
  meeting: false,
  othersError: null,
  archived: null,
};

test.describe('bridge.ts against the Rust command signatures', () => {
  const src = readFileSync(LIB_RS, 'utf8');
  const engine = readFileSync(ENGINE_RS, 'utf8');
  const rust = rustCommands(src);

  test('lib.rs takes the others-level event name from the engine and emits it for Event::OthersLevel', () => {
    expect(constant(engine, 'OTHERS_LEVEL_EVENT')).toBe('dictation-others-level');
    expect(src).not.toMatch(/pub const OTHERS_LEVEL_EVENT/);
    expect(src).toMatch(/use scriber_engine::\{[^}]*\bOTHERS_LEVEL_EVENT\b/);
    expect(src).toMatch(/Event::OthersLevel\(\w+\) => handle\.emit\(OTHERS_LEVEL_EVENT, \w+\)/);
  });

  test('the parser sees every command, and every command is registered with the handler', () => {
    expect(rust.size).toBeGreaterThanOrEqual(2);
    expect(registered(src)).toEqual([...rust.keys()].sort());
  });

  test('every bridge function sends the right command with exactly the Rust argument keys', async ({ page }) => {
    await open(page);
    const sent = await page.evaluate(async ([calls, snapshot]) => {
      const url = '/src/lib/bridge.ts';
      const bridge = (await import(/* @vite-ignore */ url)) as Record<string, (...a: unknown[]) => Promise<unknown>>;
      const log: { command: string; args: Record<string, unknown> | undefined }[] = [];
      const callbacks: ((e: unknown) => void)[] = [];
      const APP_DATA = '/Users/me/Library/Application Support/com.jasonweddington.scriber';
      // What the stubbed open panel answers: a file, then a cancel.
      let picked: string | null = '/picked/terms.txt';
      // What the stubbed save panel answers: a path, then (after CALLS) a cancel.
      let saved: string | null = '/saved/Board notes.md';
      let fullscreen: boolean | 'reject' | Promise<boolean> = true;
      const w = window as unknown as { __TAURI_INTERNALS__?: unknown };
      w.__TAURI_INTERNALS__ = {
        metadata: { currentWindow: { label: 'main' }, currentWebview: { label: 'main', windowLabel: 'main' } },
        invoke: (command: string, args?: Record<string, unknown>) => {
          log.push({ command, args });
          if (command === 'plugin:window|is_fullscreen') return fullscreen === 'reject' ? Promise.reject(new Error('gone')) : Promise.resolve(fullscreen);
          if (command === 'plugin:dialog|open') return Promise.resolve(picked);
          if (command === 'plugin:dialog|save') return Promise.resolve(saved);
          if (command === 'plugin:path|resolve_directory') return Promise.resolve(APP_DATA);
          if (command === 'plugin:path|join') return Promise.resolve((args?.paths as string[]).join('/'));
          return Promise.resolve(command === 'plugin:app|version' ? '9.9.9' : null);
        },
        // Tauri's own on macOS: the asset protocol's URL for a file.
        convertFileSrc: (path: string, protocol: string) => `${protocol}://localhost/${encodeURIComponent(path)}`,
        transformCallback: (cb: (e: unknown) => void) => {
          callbacks.push(cb);
          return callbacks.length;
        },
      };
      try {
        for (const c of calls) await bridge[c.fn]?.(...c.args);
        saved = null;
        const exportCancelled = await bridge.libraryExport?.('20261026-140309', 'Board notes');
        log.push({ command: 'exported', args: { cancelled: exportCancelled } });
        const chosen = await bridge.pickVocabularyFile?.('/data/vocabulary.txt');
        picked = null;
        const cancelled = await bridge.pickVocabularyFile?.('/data/vocabulary.txt');
        log.push({ command: 'picked', args: { chosen, cancelled } });
        picked = '/picked/Models';
        const folderChosen = await bridge.pickModelFolder?.('/data/models');
        picked = null;
        const folderCancelled = await bridge.pickModelFolder?.('/data/models');
        log.push({ command: 'foldered', args: { chosen: folderChosen, cancelled: folderCancelled } });
        const received: unknown[] = [];
        await bridge.onDictationChanged?.((p: unknown) => received.push(p));
        await bridge.onLevel?.((p: unknown) => received.push(p));
        await bridge.onOthersLevel?.((p: unknown) => received.push(['others', p]));
        // Tauri delivers an event as { event, id, payload }; the bridge hands on the payload.
        callbacks[0]?.({ event: 'dictation-changed', id: 1, payload: snapshot });
        callbacks[1]?.({ event: 'dictation-level', id: 2, payload: 0.5 });
        callbacks[2]?.({ event: 'dictation-others-level', id: 3, payload: 0.25 });
        log.push({ command: 'received', args: { received } });
        const read = await bridge.windowFullscreen?.();
        const resized: unknown[] = [];
        await bridge.onFullscreenChanged?.((on: unknown) => resized.push(on));
        const tick = () => new Promise((r) => setTimeout(r));
        const resize = { event: 'tauri://resize', id: 4, payload: { width: 800, height: 600 } };
        callbacks[3]?.(resize);
        await tick();
        fullscreen = false;
        callbacks[3]?.(resize);
        await tick();
        fullscreen = 'reject';
        callbacks[3]?.(resize);
        await tick();
        let answerFirst: (on: boolean) => void = () => undefined;
        fullscreen = new Promise<boolean>((r) => {
          answerFirst = r;
        });
        callbacks[3]?.(resize);
        fullscreen = true;
        callbacks[3]?.(resize);
        await tick();
        answerFirst(false);
        await tick();
        log.push({ command: 'fullscreen', args: { read, resized } });
        const entry = { id: '20261026-140309', title: '2026-10-26 14:03:09', summary: 'Board notes' };
        const audio = await bridge.libraryAudio?.({ ...entry, audio: 'audio.m4a' });
        const none = await bridge.libraryAudio?.({ ...entry, audio: null });
        log.push({ command: 'audio', args: { audio, none } });
        const version = await bridge.appVersion?.();
        log.push({ command: 'version', args: { version } });
      } finally {
        delete w.__TAURI_INTERNALS__;
      }
      return log;
    }, [CALLS, SNAPSHOT] as const);

    const commandCalls = sent.filter((c) => !c.command.startsWith('plugin:') && !['version', 'received', 'picked', 'foldered', 'fullscreen', 'exported', 'audio'].includes(c.command));
    expect(commandCalls.map((c) => c.command)).toEqual(CALLS.map((c) => c.command));

    for (const [i, call] of CALLS.entries()) {
      const keys = rust.get(call.command);
      expect(keys, `${call.command} is not a #[tauri::command] in lib.rs`).toBeDefined();
      const args = commandCalls[i]?.args ?? {};
      expect(Object.keys(args).sort(), `${call.command}: argument keys`).toEqual(keys);
      expect(args, `${call.command}: argument values`).toEqual(call.sent);
    }

    // Nothing in Rust is left without a bridge function.
    expect([...rust.keys()].sort()).toEqual([...new Set(CALLS.map((c) => c.command))].sort());

    // The subscription listens for the event name the Rust worker emits.
    const listened = sent
      .filter((c) => c.command === 'plugin:event|listen')
      .map((c) => (c.args as { event: string }).event);
    expect(listened).toEqual([constant(src, 'DICTATION_EVENT'), constant(src, 'LEVEL_EVENT'), constant(engine, 'OTHERS_LEVEL_EVENT'), 'tauri://resize']);

    // Full screen is read through Tauri's window API, re-read on each resize; the latest answer wins and a failed read delivers nothing.
    expect(sent.find((c) => c.command === 'fullscreen')?.args).toEqual({ read: true, resized: [true, false, true] });
    const reads = sent.filter((c) => c.command === 'plugin:window|is_fullscreen');
    expect(reads).toHaveLength(6);
    for (const r of reads) expect(r.args).toEqual({ label: 'main' });

    expect(sent.find((c) => c.command === 'received')?.args).toEqual({ received: [SNAPSHOT, 0.5, ['others', 0.25]] });

    // The vocabulary file's open panel goes through the dialog plugin, a file or null back.
    const panels = sent.filter((c) => c.command === 'plugin:dialog|open');
    expect(panels).toHaveLength(4);
    expect(panels[0]?.args).toEqual({
      options: { multiple: false, directory: false, defaultPath: '/data/vocabulary.txt', filters: [{ name: 'Text', extensions: ['txt'] }] },
    });
    expect(sent.find((c) => c.command === 'picked')?.args).toEqual({ chosen: '/picked/terms.txt', cancelled: null });
    expect(sent.find((c) => c.command === 'foldered')?.args).toEqual({ chosen: '/picked/Models', cancelled: null });
    expect(panels[2]?.args).toEqual({ options: { multiple: false, directory: true, defaultPath: '/data/models' } });

    // Export…'s save panel goes through the dialog plugin, suggesting the entry's name as a .md file; a cancel sends nothing to the core.
    const savePanels = sent.filter((c) => c.command === 'plugin:dialog|save');
    expect(savePanels).toHaveLength(2);
    expect(savePanels[0]?.args).toEqual({ options: { defaultPath: 'Board- notes.md', filters: [{ name: 'Markdown', extensions: ['md'] }] } });
    expect(savePanels[1]?.args).toEqual({ options: { defaultPath: 'Board notes.md', filters: [{ name: 'Markdown', extensions: ['md'] }] } });
    expect(sent.find((c) => c.command === 'exported')?.args).toEqual({ cancelled: null });

    // An entry's audio is its file in library/<id>/ of the app data folder, as an asset URL
    // (the CSP's media-src and the asset scope in tauri.conf.json allow exactly that); no audio, no call.
    expect(sent.filter((c) => c.command.startsWith('plugin:path|'))).toEqual([
      { command: 'plugin:path|resolve_directory', args: { directory: expect.any(Number) as unknown } },
      { command: 'plugin:path|join', args: { paths: ['/Users/me/Library/Application Support/com.jasonweddington.scriber', 'library', '20261026-140309', 'audio.m4a'] } },
    ]);
    expect(sent.find((c) => c.command === 'audio')?.args).toEqual({
      audio: 'asset://localhost/%2FUsers%2Fme%2FLibrary%2FApplication%20Support%2Fcom.jasonweddington.scriber%2Flibrary%2F20261026-140309%2Faudio.m4a',
      none: null,
    });

    // The version comes from Tauri's own app plugin, passed through.
    expect(sent.some((c) => c.command === 'plugin:app|version')).toBe(true);
    expect(sent.at(-1)).toEqual({ command: 'version', args: { version: '9.9.9' } });
  });

  test('the stub is gone afterwards: the page is back on the mock', async ({ page }) => {
    await open(page);
    await expect(page.locator('html')).toHaveAttribute('data-bridge', 'mock');
    expect(await page.evaluate(() => '__TAURI_INTERNALS__' in window)).toBe(false);
  });

  test('the browser mock suppresses ordinary-word learning with the checked-in SCOWL dictionary', async ({ page }) => {
    await open(page);
    await expect(page.locator('html')).toHaveAttribute('data-bridge', 'mock');
    const outcome = await page.evaluate(async () => {
      const url = '/src/lib/bridge.ts';
      const bridge = (await import(/* @vite-ignore */ url)) as {
        act: (action: string, text?: string) => Promise<{ phase: string; text: string; learned: string[] }>;
        dictationState: () => Promise<{ phase: string; text: string; learned: string[] }>;
      };
      await bridge.act('new', '');
      await bridge.act('record', '');
      await bridge.act('done', '');
      let state = await bridge.dictationState();
      for (let i = 0; i < 20 && state.phase !== 'finished'; i++) {
        await new Promise((r) => setTimeout(r, 10));
        state = await bridge.dictationState();
      }
      const ordinary = await bridge.act('copy', state.text.replace('part', 'port'));
      const intentional = await bridge.act('copy', ordinary.text.replace('dictation', 'Dictation'));
      return {
        ordinaryLearned: ordinary.learned,
        intentionalLearned: intentional.learned,
      };
    });
    expect(outcome.ordinaryLearned).toEqual([]);
    expect(outcome.intentionalLearned).toEqual(['Dictation']);
  });
});
