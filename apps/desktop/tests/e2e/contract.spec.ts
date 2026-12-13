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

const LIB_RS = resolve(process.cwd(), 'src-tauri/src/lib.rs');
const FIXTURE = resolve(process.cwd(), '../../crates/scriber-core/tests/fixtures/bridge-shapes.json');
const SPEECH_MODELS_INFO = (JSON.parse(readFileSync(FIXTURE, 'utf8')) as { speechModelsInfo: unknown }).speechModelsInfo;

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
  if (!m?.[1]) throw new Error(`${name} not found in lib.rs`);
  return m[1];
}

/** Strips Rust line and block comments while preserving string literals. */
function stripRustComments(src: string): string {
  let out = '';
  let i = 0;
  while (i < src.length) {
    const ch = src[i];
    const next = src[i + 1];
    if (ch === '"') {
      out += ch;
      i++;
      while (i < src.length) {
        const c = src[i] ?? '';
        out += c;
        i++;
        if (c === '\\' && i < src.length) {
          out += src[i] ?? '';
          i++;
        } else if (c === '"') {
          break;
        }
      }
      continue;
    }
    if (ch === '/' && next === '/') {
      i += 2;
      while (i < src.length && src[i] !== '\n') i++;
      continue;
    }
    if (ch === '/' && next === '*') {
      let depth = 1;
      i += 2;
      while (i < src.length && depth > 0) {
        if (src[i] === '/' && src[i + 1] === '*') {
          depth++;
          i += 2;
        } else if (src[i] === '*' && src[i + 1] === '/') {
          depth--;
          i += 2;
        } else {
          i++;
        }
      }
      continue;
    }
    out += ch ?? '';
    i++;
  }
  return out;
}

/** Extracts the brace-balanced body of the first Rust function matching `sigRe`. */
function extractFnBody(code: string, sigRe: RegExp): string {
  const m = sigRe.exec(code);
  if (!m) throw new Error(`function matching ${String(sigRe)} not found in lib.rs`);
  let i = m.index + m[0].length;
  let depth = 1;
  const start = i;
  while (i < code.length && depth > 0) {
    const ch = code[i];
    if (ch === '"') {
      i++;
      while (i < code.length) {
        const c = code[i];
        i++;
        if (c === '\\') i++;
        else if (c === '"') break;
      }
      continue;
    }
    if (ch === '{') depth++;
    else if (ch === '}') depth--;
    i++;
  }
  if (depth !== 0) throw new Error(`unterminated function body for ${String(sigRe)}`);
  return code.slice(start, i - 1);
}

/**
 * Source-level tripwire tracing native macOS About credits in lib.rs:
 * scriber_core::speech::about_credits() -> AboutMetadata::credits ->
 * PredefinedMenuItem::about -> returned application Menu -> .menu(...) in run().
 */
function assertNativeAboutMenu(src: string): void {
  const code = stripRustComments(src);
  const runBody = extractFnBody(code, /\bpub\s+fn\s+run\s*\([^)]*\)\s*->[^{]*\{/);
  const menuReg = /\.menu\(\s*([A-Za-z_]\w*)\s*\)/.exec(runBody);
  if (!menuReg?.[1]) {
    throw new Error('run() does not register an application menu via .menu(<fn>)');
  }
  const menuFn = menuReg[1];
  const fnPrefix = new RegExp(`(?:#\\[[^\\]]*\\]\\s*)*fn\\s+${menuFn}\\s*\\(`).exec(code);
  if (fnPrefix?.[0].includes('cfg(target_os')) {
    throw new Error(`${menuFn} is gated out with #[cfg(target_os = ...)], skipping non-macOS clippy`);
  }
  const menuBody = extractFnBody(code, new RegExp(`\\bfn\\s+${menuFn}\\s*\\([^)]*\\)\\s*->\\s*tauri::Result<Menu<[^>]+>>\\s*\\{`));

  const aboutDecl = /let\s+(\w+)\s*=\s*AboutMetadata\s*\{([\s\S]*?)\};/.exec(menuBody);
  if (!aboutDecl?.[1] || !aboutDecl[2]) {
    throw new Error(`${menuFn} does not construct AboutMetadata`);
  }
  const [, aboutVar, aboutFields] = aboutDecl;
  if (!/\bname\s*:\s*Some\([^)]*\.name\b/.test(aboutFields)) {
    throw new Error(`${menuFn} AboutMetadata does not preserve standard package name`);
  }
  if (!/\bversion\s*:\s*Some\([^)]*\.version\b/.test(aboutFields)) {
    throw new Error(`${menuFn} AboutMetadata does not preserve standard package version`);
  }
  if (!/\bcredits\s*:\s*Some\(\s*scriber_core::speech::about_credits\(\)/.test(aboutFields)) {
    throw new Error(`${menuFn} AboutMetadata::credits is not populated from scriber_core::speech::about_credits()`);
  }

  const appSubMatch = new RegExp(
    `let\\s+(\\w+)\\s*=\\s*Submenu::with_items\\([\\s\\S]*?PredefinedMenuItem::about\\([^,]+,\\s*None,\\s*Some\\(${aboutVar}\\)\\)\\?[\\s\\S]*?\\)\\?;`,
  ).exec(menuBody);
  if (!appSubMatch?.[1]) {
    throw new Error(`${menuFn} does not attach PredefinedMenuItem::about(..., Some(${aboutVar})) to an application Submenu`);
  }
  const appSubVar = appSubMatch[1];

  const returnedMenu = /Menu::with_items\([^,]+,\s*&\[([\s\S]*?)\]\s*\)\s*$/.exec(menuBody.trim());
  if (!returnedMenu?.[1] || !new RegExp(`&${appSubVar}\\b`).test(returnedMenu[1])) {
    throw new Error(`${menuFn} does not return Menu::with_items including &${appSubVar}`);
  }
  for (const required of ['WINDOW_SUBMENU_ID', 'HELP_SUBMENU_ID', 'PredefinedMenuItem::quit', 'PredefinedMenuItem::copy', 'PredefinedMenuItem::fullscreen']) {
    if (!menuBody.includes(required)) {
      throw new Error(`${menuFn} is missing standard macOS menu entry ${required}`);
    }
  }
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
  { fn: 'libraryList', args: [], command: 'library_list', sent: {} },
  { fn: 'libraryGet', args: ['20261026-140309'], command: 'library_get', sent: { id: '20261026-140309' } },
  { fn: 'libraryCopy', args: ['20261026-140309'], command: 'library_copy', sent: { id: '20261026-140309' } },
  { fn: 'settingsGet', args: [], command: 'settings_get', sent: {} },
  {
    fn: 'settingsSet',
    args: [{ summaries: false, libraryOpen: true, vocabulary: '/data/vocabulary.txt', cleanup: true, summaryModel: 'gemma3:4b', cleanupModel: 'qwen3.8:27b-mlx', libraryWidth: 300, inputDevice: 'AirPods Pro', silenceSplitMs: 2500, keepSegments: true, learnedVocabulary: '/data/learned.txt', modelFolder: '/data/models', toggleShortcut: 'Opt+Cmd+D', pauseShortcut: 'Opt+Cmd+P', copySound: true, speechModel: 'parakeet-tdt-0.6b-v3', autoCheckUpdates: false }],
    command: 'settings_set',
    sent: { settings: { summaries: false, libraryOpen: true, vocabulary: '/data/vocabulary.txt', cleanup: true, summaryModel: 'gemma3:4b', cleanupModel: 'qwen3.8:27b-mlx', libraryWidth: 300, inputDevice: 'AirPods Pro', silenceSplitMs: 2500, keepSegments: true, learnedVocabulary: '/data/learned.txt', modelFolder: '/data/models', toggleShortcut: 'Opt+Cmd+D', pauseShortcut: 'Opt+Cmd+P', copySound: true, speechModel: 'parakeet-tdt-0.6b-v3', autoCheckUpdates: false } },
  },
  { fn: 'vocabularyOpen', args: [], command: 'vocabulary_open', sent: {} },
  { fn: 'learnedVocabularyOpen', args: [], command: 'learned_vocabulary_open', sent: {} },
  { fn: 'speechModels', args: [], command: 'speech_models', sent: {} },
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
  requestedModel: null,
  effectiveModel: 'whisper-large-v3-turbo',
};

test.describe('bridge.ts against the Rust command signatures', () => {
  const src = readFileSync(LIB_RS, 'utf8');
  const rust = rustCommands(src);

  test('the parser sees every command, and every command is registered with the handler', () => {
    expect(rust.size).toBeGreaterThanOrEqual(2);
    expect(registered(src)).toEqual([...rust.keys()].sort());
  });

  test('run() registers the macOS application menu with PredefinedMenuItem::about credits from scriber_core::speech::about_credits()', () => {
    assertNativeAboutMenu(src);

    // Self-check: removing any link in the chain trips the contract check.
    expect(() => {
      assertNativeAboutMenu(src.replace('builder = builder.menu(app_menu);', ''));
    }).toThrow(/does not register an application menu/);
    expect(() => {
      assertNativeAboutMenu(src.replace('PredefinedMenuItem::about(app, None, Some(about))?', 'PredefinedMenuItem::separator(app)?'));
    }).toThrow(/PredefinedMenuItem::about/);
    expect(() => {
      assertNativeAboutMenu(src.replace('credits: Some(scriber_core::speech::about_credits().to_string()),', ''));
    }).toThrow(/AboutMetadata::credits/);
    expect(() => {
      assertNativeAboutMenu(src.replace('scriber_core::speech::about_credits()', '"hardcoded"'));
    }).toThrow(/scriber_core::speech::about_credits/);
    expect(() => {
      assertNativeAboutMenu(src.replace('&app_sub, ', ''));
    }).toThrow(/does not return Menu::with_items including &app_sub/);
  });

  test('every bridge function sends the right command with exactly the Rust argument keys', async ({ page }) => {
    await open(page);
    const { log: sent, speechModelsResult } = await page.evaluate(async ([calls, snapshot, speechModelsFixture]) => {
      const url = '/src/lib/bridge.ts';
      const bridge = (await import(/* @vite-ignore */ url)) as Record<string, (...a: unknown[]) => Promise<unknown>>;
      const log: { command: string; args: Record<string, unknown> | undefined }[] = [];
      const callbacks: ((e: unknown) => void)[] = [];
      // What the stubbed open panel answers: a file, then a cancel.
      let picked: string | null = '/picked/terms.txt';
      let fullscreen: boolean | 'reject' | Promise<boolean> = true;
      let speechModelsResult: unknown = null;
      const w = window as unknown as { __TAURI_INTERNALS__?: unknown };
      w.__TAURI_INTERNALS__ = {
        metadata: { currentWindow: { label: 'main' }, currentWebview: { label: 'main', windowLabel: 'main' } },
        invoke: (command: string, args?: Record<string, unknown>) => {
          log.push({ command, args });
          if (command === 'plugin:window|is_fullscreen') return fullscreen === 'reject' ? Promise.reject(new Error('gone')) : Promise.resolve(fullscreen);
          if (command === 'plugin:dialog|open') return Promise.resolve(picked);
          if (command === 'speech_models') return Promise.resolve(speechModelsFixture);
          return Promise.resolve(command === 'plugin:app|version' ? '9.9.9' : null);
        },
        transformCallback: (cb: (e: unknown) => void) => {
          callbacks.push(cb);
          return callbacks.length;
        },
      };
      try {
        for (const c of calls) {
          const result = await bridge[c.fn]?.(...c.args);
          if (c.command === 'speech_models') speechModelsResult = result;
        }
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
        // Tauri delivers an event as { event, id, payload }; the bridge hands on the payload.
        callbacks[0]?.({ event: 'dictation-changed', id: 1, payload: snapshot });
        callbacks[1]?.({ event: 'dictation-level', id: 2, payload: 0.5 });
        log.push({ command: 'received', args: { received } });
        const read = await bridge.windowFullscreen?.();
        const resized: unknown[] = [];
        await bridge.onFullscreenChanged?.((on: unknown) => resized.push(on));
        const tick = () => new Promise((r) => setTimeout(r));
        const resize = { event: 'tauri://resize', id: 3, payload: { width: 800, height: 600 } };
        callbacks[2]?.(resize);
        await tick();
        fullscreen = false;
        callbacks[2]?.(resize);
        await tick();
        fullscreen = 'reject';
        callbacks[2]?.(resize);
        await tick();
        let answerFirst: (on: boolean) => void = () => undefined;
        fullscreen = new Promise<boolean>((r) => {
          answerFirst = r;
        });
        callbacks[2]?.(resize);
        fullscreen = true;
        callbacks[2]?.(resize);
        await tick();
        answerFirst(false);
        await tick();
        log.push({ command: 'fullscreen', args: { read, resized } });
        const version = await bridge.appVersion?.();
        log.push({ command: 'version', args: { version } });
      } finally {
        delete w.__TAURI_INTERNALS__;
      }
      return { log, speechModelsResult };
    }, [CALLS, SNAPSHOT, SPEECH_MODELS_INFO] as const);

    const commandCalls = sent.filter((c) => !c.command.startsWith('plugin:') && !['version', 'received', 'picked', 'foldered', 'fullscreen'].includes(c.command));
    expect(commandCalls.map((c) => c.command)).toEqual(CALLS.map((c) => c.command));

    for (const [i, call] of CALLS.entries()) {
      const keys = rust.get(call.command);
      expect(keys, `${call.command} is not a #[tauri::command] in lib.rs`).toBeDefined();
      const args = commandCalls[i]?.args ?? {};
      expect(Object.keys(args).sort(), `${call.command}: argument keys`).toEqual(keys);
      expect(args, `${call.command}: argument values`).toEqual(call.sent);
    }
    expect(speechModelsResult).toEqual(SPEECH_MODELS_INFO);

    // Nothing in Rust is left without a bridge function.
    expect([...rust.keys()].sort()).toEqual([...new Set(CALLS.map((c) => c.command))].sort());

    // The subscription listens for the event name the Rust worker emits.
    const listened = sent
      .filter((c) => c.command === 'plugin:event|listen')
      .map((c) => (c.args as { event: string }).event);
    expect(listened).toEqual([constant(src, 'DICTATION_EVENT'), constant(src, 'LEVEL_EVENT'), 'tauri://resize']);

    // Full screen is read through Tauri's window API, re-read on each resize; the latest answer wins and a failed read delivers nothing.
    expect(sent.find((c) => c.command === 'fullscreen')?.args).toEqual({ read: true, resized: [true, false, true] });
    const reads = sent.filter((c) => c.command === 'plugin:window|is_fullscreen');
    expect(reads).toHaveLength(6);
    for (const r of reads) expect(r.args).toEqual({ label: 'main' });

    expect(sent.find((c) => c.command === 'received')?.args).toEqual({ received: [SNAPSHOT, 0.5] });

    // The vocabulary file's open panel goes through the dialog plugin, a file or null back.
    const panels = sent.filter((c) => c.command === 'plugin:dialog|open');
    expect(panels).toHaveLength(4);
    expect(panels[0]?.args).toEqual({
      options: { multiple: false, directory: false, defaultPath: '/data/vocabulary.txt', filters: [{ name: 'Text', extensions: ['txt'] }] },
    });
    expect(sent.find((c) => c.command === 'picked')?.args).toEqual({ chosen: '/picked/terms.txt', cancelled: null });
    expect(sent.find((c) => c.command === 'foldered')?.args).toEqual({ chosen: '/picked/Models', cancelled: null });
    expect(panels[2]?.args).toEqual({ options: { multiple: false, directory: true, defaultPath: '/data/models' } });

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
