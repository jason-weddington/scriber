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
const SHAPES = JSON.parse(readFileSync(FIXTURE, 'utf8')) as {
  settings: Record<string, unknown>;
  settingsUnset: Record<string, unknown>;
  speechModelsInfo: unknown;
  updaterSnapshotIdle: unknown;
  updaterSnapshotAvailable: unknown;
  updaterSnapshotDownloading: unknown;
  updaterSnapshotReadyToRestart: unknown;
};
const SPEECH_MODELS_INFO = SHAPES.speechModelsInfo;
const UPDATER_FIXTURES = {
  idle: SHAPES.updaterSnapshotIdle,
  available: SHAPES.updaterSnapshotAvailable,
  downloading: SHAPES.updaterSnapshotDownloading,
  readyToRestart: SHAPES.updaterSnapshotReadyToRestart,
};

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

/**
 * Source-level tripwire pinning both ordinary Quit paths (tray Quit in
 * `on_menu_event` and native Cmd-Q via `PredefinedMenuItem::quit` + AppKit
 * hook in `Updater::start`), committed `settings_set` notification, and
 * terminal `engine.shutdown()` in `RunEvent::Exit`.
 */
function assertUpdaterQuitWiring(src: string): void {
  const code = stripRustComments(src);
  const menuEventBody = extractFnBody(code, /\bfn\s+on_menu_event\s*\([^)]*\)\s*\{/);
  if (/\bapp\.exit\s*\(/.test(menuEventBody)) {
    throw new Error('on_menu_event calls app.exit(...) directly instead of forwarding to the updater quit flow');
  }
  if (!/if\s+id\s*==\s*"quit"\s*\{[^}]*request_ordinary_quit\s*\(\s*app\s*\)/.test(menuEventBody)) {
    throw new Error('on_menu_event does not forward tray quit to request_ordinary_quit(app)');
  }
  const quitHelperBody = extractFnBody(code, /\bfn\s+request_ordinary_quit\s*\([^)]*\)\s*\{/);
  if (!quitHelperBody.includes('try_state::<Updater>()') || !quitHelperBody.includes('updater.request_ordinary_quit()')) {
    throw new Error('request_ordinary_quit does not delegate to Updater::request_ordinary_quit()');
  }
  const appMenuBody = extractFnBody(code, /\bfn\s+app_menu\s*\([^)]*\)\s*->\s*tauri::Result<Menu<[^>]+>>\s*\{/);
  if (!appMenuBody.includes('PredefinedMenuItem::quit')) {
    throw new Error('app_menu is missing PredefinedMenuItem::quit for the native Cmd-Q AppKit path');
  }
  for (const [command, save] of [
    ['settings_set', 'engine.set_settings(settings)'],
    ['settings_reset', 'engine.reset_settings()'],
  ] as const) {
    const body = extractFnBody(code, new RegExp(String.raw`\bpub\(crate\)\s+async\s+fn\s+${command}\s*\([^)]*\)\s*->[^{]*\{`));
    if (body.replace(/\s+/g, ' ').trim().replace(/^\{ ?| ?\}$/g, '') !== `after_settings_saved(&app, engine.inner(), ${save})`) {
      throw new Error(`${command} does not hand ${save} to after_settings_saved`);
    }
  }
  const saved = extractFnBody(code, /\bfn\s+after_settings_saved\s*\([^)]*\)\s*->[^{]*\{/);
  const order = [
    'result.map_err(|e| e.to_string())?',
    'shown.copy_sound.store(saved.copy_sound',
    'shown.auto_paste.store(saved.auto_paste',
    'menubar::Log::Sound',
    'register_shortcuts(app, engine, "settings")',
    'updater.on_settings_saved()',
  ].map((step) => saved.indexOf(step));
  if (order.some((at, i) => at === -1 || at < (order[i - 1] ?? 0))) {
    throw new Error('after_settings_saved does not, only on success, cache, log, re-register and call updater.on_settings_saved()');
  }
  if (!/generate_handler!\[[^\]]*commands::settings_set,[^\]]*commands::settings_reset\b/.test(code)) {
    throw new Error('settings_set and settings_reset are not both registered');
  }
  const runBody = extractFnBody(code, /\bpub\s+fn\s+run\s*\([^)]*\)\s*->[^{]*\{/);
  if (!runBody.includes('Updater::start(') || !runBody.includes('UPDATER_EVENT') || !runBody.includes('.exit(0)')) {
    throw new Error('run() setup does not start Updater with UPDATER_EVENT and safe-exit exit(0) callback');
  }
  const exitBody = extractFnBody(runBody, /tauri::RunEvent::Exit\s*=>\s*\{/);
  if (!exitBody.includes('engine.shutdown()')) {
    throw new Error('RunEvent::Exit does not preserve engine.shutdown()');
  }
}

function assertAutoPasteWiring(src: string): void {
  const code = stripRustComments(src);
  const body = (name: string) => extractFnBody(code, new RegExp(String.raw`\bfn ${name}\([^)]*\)[^{]*\{`));
  const openAccess = body('accessibility_open');
  const target = 'x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility';
  expect(openAccess).toContain(`.arg("${target}")`);
  expect(openAccess).toContain('CGRequestPostEventAccess()');
  expect(code.match(/CGRequestPostEventAccess\(/g)).toHaveLength(1);
  expect(code.match(/x-apple\.systempreferences:/g)).toHaveLength(1);
  expect(body('accessibility_status')).toContain('paste_trusted()');
  expect(body('paste_trusted')).toContain('CGPreflightPostEventAccess()');

  expect(body('register_shortcuts')).toContain('on_shortcut(handle, event, true)');
  expect(body('on_shortcut')).toMatch(
    /ShortcutState::Pressed[\s\S]*auto_paste: [^\n]*shown\.auto_paste\.load[\s\S]*scriber_focused: scriber_focused\(app\)[\s\S]*on_tray_thread[\s\S]*engine\.toggle_with_done\(\|\| ACCEPTED_DONE\.set\(Some\(finish\)\)\)/,
  );
  expect(body('run')).toMatch(
    /Event::State\(s\) => \{\s*let finish = ACCEPTED_DONE\.take\(\);[\s\S]*run_on_main_thread\(move \|\| refresh\(&posted, &s, finish\)\)/,
  );
  const refresh = body('refresh');
  expect(refresh).toMatch(
    /let auto_paste = shown\.auto_paste\.load[\s\S]*scriber_focused\(app\)[\s\S]*accepted_done\(finish\)[\s\S]*observe\(previous, snapshot, auto_paste, focus\)/,
  );
  expect(refresh).toMatch(
    /if reason == menubar::PasteReason::Post \{\s*let supported = cfg!\(target_os = "macos"\);\s*let trusted = supported && paste_trusted\(\);\s*let clipboard = if trusted \{\s*match app\.clipboard\(\)\.read_text\(\) \{\s*Ok\(text\) if text == snapshot\.text => menubar::PasteClipboard::Matches/,
  );
  expect(refresh).toMatch(
    /reason = menubar::paste_checks\(supported, trusted, clipboard\);\s*}\s*let posted = if reason == menubar::PasteReason::Post \{ post_paste\(\) \} else \{ Ok\(\(\)\) \};/,
  );
  expect(refresh).not.toMatch(/\.write_text\(/);
  expect(refresh).toMatch(
    /engine\.log_menubar\(&menubar::paste_log\(previous, auto_paste, reason, posted\)\);\s*}[\s\S]*menubar::sound\([\s\S]*menubar::notice\(/,
  );
  expect(refresh.match(/menubar::paste_log\(/g)).toHaveLength(1);
  const post = body('post_paste');
  expect(post).toMatch(
    /new_keyboard_event\(None, 0x09, true\)[\s\S]*new_keyboard_event\(None, 0x09, false\)[\s\S]*set_flags\(Some\(&down\), CGEventFlags::MaskCommand\);\s*CGEvent::set_flags\(Some\(&up\), CGEventFlags::MaskCommand\);[\s\S]*frontmost_pid\(\)[\s\S]*post_to_pid\(pid, Some\(&down\)\);\s*CGEvent::post_to_pid\(pid, Some\(&up\)\);/,
  );
  expect(code.match(/CGEvent::post_to_pid\(/g)).toHaveLength(2);
}

function assertCopyNotificationWiring(src: string): void {
  const code = stripRustComments(src);
  const body = (name: string) => extractFnBody(code, new RegExp(String.raw`\bfn ${name}\([^)]*\)[^{]*\{`));
  expect(body('run')).toContain('copy_notification: AtomicBool::new(settings.copy_notification)');
  expect(body('after_settings_saved')).toContain('shown.copy_notification.store(saved.copy_notification, Ordering::SeqCst)');
  expect(body('refresh')).toMatch(
    /let wanted = menubar::notice\(previous, snapshot, shown\.copy_notification\.load\(Ordering::SeqCst\)\);\s*let Some\(notice\) = wanted\.or_else\(\|\| menubar::notice\(previous, snapshot, true\)\) else \{ return; \};[\s\S]*if wanted\.is_none\(\) \{\s*\("off", None\)\s*\} else if visible \{\s*\("skipped", None\)[\s\S]*Log::Notify \{[^}]*outcome/,
  );
}

function assertStartSoundWiring(src: string): void {
  const code = stripRustComments(src);
  const body = (name: string) => extractFnBody(code, new RegExp(String.raw`\bfn ${name}\([^)]*\)[^{]*\{`));
  const refresh = body('refresh');
  expect(refresh.match(/menubar::sound\(/g)).toHaveLength(1);
  expect(refresh).toMatch(
    /matches!\(snapshot\.phase, Phase::Recording \| Phase::Finished\)[\s\S]*menubar::sound\(previous, snapshot, on\)[\s\S]*Phase::Recording => "start", Phase::Finished => "finish"/,
  );
  expect(refresh).toMatch(
    /matches!\(decision, menubar::Sound::Start \| menubar::Sound::Play\)[\s\S]*play_sound\([\s\S]*Log::Sound \{ trigger, phase: &snapshot\.phase\.to_string\(\), previous: Some\(&previous\.to_string\(\)\), copy_sound: on, reason: decision\.reason\(\), outcome: "skipped"/,
  );
  const play = body('play_sound');
  expect(play).toMatch(
    /on_tray_thread[\s\S]*let file = if decision == menubar::Sound::Start \{ engine\.start_sound_path\(menubar::START_SOUND\) \} else \{ Ok\(menubar::COPY_SOUND\.to_string\(\)\) \};\s*let \(outcome, error\) = menubar::sound_outcome\(file, \|file\| match std::process::Command::new\("afplay"\)\.arg\(file\)\.status\(\)/,
  );
  // One player for both sounds, with no `-t` and no other way to the uncut start sound.
  expect(play.match(/Command::new\(/g)).toHaveLength(1);
  expect(play.match(/\.args?\(/g)).toHaveLength(1);
  expect(play.match(/menubar::START_SOUND\b/g)).toHaveLength(1);
  expect(play).toMatch(
    /Log::Sound \{ trigger, phase: &phase, previous: Some\(&previous\), copy_sound, reason: decision\.reason\(\), outcome, error: error\.as_deref\(\) \}/,
  );
}

// The global shortcuts are off during a capture, and a save that lands around
// its end still leaves the newest chords registered.
function assertShortcutsCaptureWiring(src: string): void {
  const code = stripRustComments(src);
  const body = (name: string) => extractFnBody(code, new RegExp(String.raw`\bfn ${name}\([^)]*\)[^{]*\{`));
  const lock = 'SHORTCUTS.lock().unwrap_or_else(';
  expect(code).toContain('static SHORTCUTS: Mutex<()>');
  expect(code).toMatch(/generate_handler!\[[^\]]*commands::shortcuts_capture\b/);
  expect(body('shortcuts_capture')).toMatch(
    /if active \{ let _lock = super::SHORTCUTS\.lock\(\)\.unwrap_or_else\([^)]*\); super::unregister_shortcuts\(&app, engine\.inner\(\), "capture"\); \} else \{ super::register_shortcuts\(&app, engine\.inner\(\), "capture"\); \}/,
  );
  const register = body('register_shortcuts');
  const steps = [`let _lock = ${lock}`, 'engine.toggle_accelerator()', 'engine.pause_accelerator()', 'if trigger != "launch" { unregister_shortcuts(app, engine, trigger); }', '.on_shortcut('];
  const at = steps.map((step) => register.indexOf(step));
  expect(at).not.toContain(-1);
  // The lock comes first, and the old chords go before the new ones register.
  expect(at[0]).toBe(Math.min(...at));
  expect(at[3]).toBeLessThan(at[4] ?? -1);
  expect(body('unregister_shortcuts')).toContain('unregister_all()');
  expect(body('after_settings_saved')).toContain('register_shortcuts(app, engine, "settings")');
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
    fn: 'settingsReset',
    args: [],
    command: 'settings_reset',
    sent: {},
  },
  {
    fn: 'settingsSet',
    args: [SHAPES.settings],
    command: 'settings_set',
    sent: { settings: SHAPES.settings },
  },
  {
    fn: 'settingsSet',
    args: [SHAPES.settingsUnset],
    command: 'settings_set',
    sent: { settings: SHAPES.settingsUnset },
  },
  { fn: 'vocabularyOpen', args: [], command: 'vocabulary_open', sent: {} },
  { fn: 'learnedVocabularyOpen', args: [], command: 'learned_vocabulary_open', sent: {} },
  { fn: 'speechModels', args: [], command: 'speech_models', sent: {} },
  { fn: 'ollamaModels', args: [], command: 'ollama_models', sent: {} },
  { fn: 'inputDevices', args: [], command: 'input_devices', sent: {} },
  { fn: 'accessibilityStatus', args: [], command: 'accessibility_status', sent: {} },
  { fn: 'accessibilityOpen', args: [], command: 'accessibility_open', sent: {} },
  { fn: 'shortcutsCapture', args: [true], command: 'shortcuts_capture', sent: { active: true } },
  { fn: 'shortcutsCapture', args: [false], command: 'shortcuts_capture', sent: { active: false } },
  { fn: 'updaterState', args: [], command: 'updater_state', sent: {} },
  { fn: 'updaterAct', args: ['check'], command: 'updater_act', sent: { action: 'check' } },
  { fn: 'updaterAct', args: ['download'], command: 'updater_act', sent: { action: 'download' } },
  { fn: 'updaterAct', args: ['install'], command: 'updater_act', sent: { action: 'install' } },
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

  test('tray Quit and native Cmd-Q route through the updater quit flow while preserving Engine::shutdown in RunEvent::Exit', () => {
    assertUpdaterQuitWiring(src);

    // Self-checks: breaking any link in the quit or shutdown chain trips the contract check.
    expect(() => {
      assertUpdaterQuitWiring(src.replace('request_ordinary_quit(app);', 'app.exit(0);'));
    }).toThrow(/app\.exit/);
    expect(() => {
      assertUpdaterQuitWiring(src.replace('updater.request_ordinary_quit()', 'app.exit(0)'));
    }).toThrow(/Updater::request_ordinary_quit/);
    expect(() => {
      assertUpdaterQuitWiring(src.replace('&PredefinedMenuItem::quit(app, None)?,', ''));
    }).toThrow(/PredefinedMenuItem::quit/);
    expect(() => {
      assertUpdaterQuitWiring(src.replace('updater.on_settings_saved();', ''));
    }).toThrow(/updater\.on_settings_saved/);
    expect(() => {
      assertUpdaterQuitWiring(src.replace('let _report = engine.shutdown();', ''));
    }).toThrow(/engine\.shutdown/);
  });

  test('native paste uses the accepted Done context and logs the guarded dispatch before notification', () => {
    assertAutoPasteWiring(src);
    assertStartSoundWiring(src);
    const log = 'engine.log_menubar(&menubar::paste_log(previous, auto_paste, reason, posted));';
    const notice = 'let Some(notice) = wanted.or_else(|| menubar::notice(previous, snapshot, true)) else { return; };';
    for (const mutated of [
      src.replace('?Privacy_Accessibility', '?Privacy_Microphone'),
      src.replace('if reason == menubar::PasteReason::Post { post_paste()', 'if true { post_paste()'),
      src.replace('CGEvent::post_to_pid(pid, Some(&up));', ''),
      src.replace(log, ''),
      src.replace(log, '').replace(notice, `${notice} ${log}`),
      src.replace('reason, posted));', 'reason, Ok(())));'),
    ]) {
      expect(() => {
        assertAutoPasteWiring(mutated);
      }).toThrow();
    }
  });

  test('a shortcut capture turns the global shortcuts off and back on, in one order with a save', () => {
    assertShortcutsCaptureWiring(src);
    for (const mutated of [
      src.replace('let _lock = SHORTCUTS.lock()', 'let _lock = OTHER.lock()'),
      src.replace('let _lock = super::SHORTCUTS.lock().unwrap_or_else(super::PoisonError::into_inner); ', ''),
      src.replace('if trigger != "launch" { unregister_shortcuts(app, engine, trigger); }', ''),
      src.replace('super::register_shortcuts(&app, engine.inner(), "capture")', 'super::register_shortcuts(&app, engine.inner(), "launch")'),
      src.replace('commands::shortcuts_capture, ', ''),
    ]) {
      expect(mutated).not.toEqual(src);
      expect(() => {
        assertShortcutsCaptureWiring(mutated);
      }).toThrow();
    }
  });

  test('the copied-notification setting is cached and a suppressed notification is logged as off', () => {
    assertCopyNotificationWiring(src);
    for (const mutated of [
      src.replace('shown.copy_notification.store(saved.copy_notification, Ordering::SeqCst); ', ''),
      src.replace('AtomicBool::new(settings.copy_notification)', 'AtomicBool::new(true)'),
      src.replace('shown.copy_notification.load(Ordering::SeqCst)', 'true'),
      src.replace('("off", None)', '("skipped", None)'),
    ]) {
      expect(mutated).not.toEqual(src);
      expect(() => {
        assertCopyNotificationWiring(mutated);
      }).toThrow();
    }
  });

  test('recording starts play one pop and log the start decision alongside the finish sound', () => {
    assertStartSoundWiring(src);
    const start = 'engine.start_sound_path(menubar::START_SOUND)';
    for (const mutated of [
      src.replace(start, 'Ok(menubar::START_SOUND.to_string())'),
      src.replace(start, 'engine.start_sound_path(menubar::START_SOUND).or_else(|_| Ok(menubar::START_SOUND.to_string()))'),
      src.replace('.arg(file)', '.args(["-t", "0.06", file])'),
      src.replace('.arg(file)', ''),
      src.replace('menubar::Sound::Start | menubar::Sound::Play', 'menubar::Sound::Play'),
      src.replace('Phase::Recording => "start", ', ''),
      src.replace('Ok(menubar::COPY_SOUND.to_string())', 'Err(String::new())'),
    ]) {
      expect(mutated).not.toEqual(src);
      expect(() => {
        assertStartSoundWiring(mutated);
      }).toThrow();
    }
  });

  test('every bridge function sends the right command with exactly the Rust argument keys', async ({ page }) => {
    await open(page);
    const { log: sent, speechModelsResult, updaterResults } = await page.evaluate(async ([calls, snapshot, speechModelsFixture, updaterFixtures]) => {
      const url = '/src/lib/bridge.ts';
      const bridge = (await import(/* @vite-ignore */ url)) as Record<string, (...a: unknown[]) => Promise<unknown>>;
      const log: { command: string; args: Record<string, unknown> | undefined }[] = [];
      const callbacks: ((e: unknown) => void)[] = [];
      // What the stubbed open panel answers: a file, then a cancel.
      let picked: string | null = '/picked/terms.txt';
      let fullscreen: boolean | 'reject' | Promise<boolean> = true;
      let speechModelsResult: unknown = null;
      const updaterResults: unknown[] = [];
      const w = window as unknown as { __TAURI_INTERNALS__?: unknown };
      w.__TAURI_INTERNALS__ = {
        metadata: { currentWindow: { label: 'main' }, currentWebview: { label: 'main', windowLabel: 'main' } },
        invoke: (command: string, args?: Record<string, unknown>) => {
          log.push({ command, args });
          if (command === 'plugin:window|is_fullscreen') return fullscreen === 'reject' ? Promise.reject(new Error('gone')) : Promise.resolve(fullscreen);
          if (command === 'plugin:dialog|open') return Promise.resolve(picked);
          if (command === 'speech_models') return Promise.resolve(speechModelsFixture);
          if (command === 'accessibility_status') return Promise.resolve(true);
          if (command === 'accessibility_open') return Promise.resolve(null);
          if (command === 'updater_state') return Promise.resolve(updaterFixtures.idle);
          if (command === 'updater_act') {
            if (args?.action === 'check') return Promise.resolve(updaterFixtures.available);
            if (args?.action === 'download') return Promise.resolve(updaterFixtures.downloading);
            return Promise.resolve(updaterFixtures.readyToRestart);
          }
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
          if (c.command === 'updater_state' || c.command === 'updater_act') updaterResults.push(result);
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
        await bridge.onUpdaterChanged?.((p: unknown) => received.push(p));
        // Tauri delivers an event as { event, id, payload }; the bridge hands on the payload.
        callbacks[0]?.({ event: 'dictation-changed', id: 1, payload: snapshot });
        callbacks[1]?.({ event: 'dictation-level', id: 2, payload: 0.5 });
        callbacks[2]?.({ event: 'updater-changed', id: 3, payload: updaterFixtures.available });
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
        const version = await bridge.appVersion?.();
        log.push({ command: 'version', args: { version } });
      } finally {
        delete w.__TAURI_INTERNALS__;
      }
      return { log, speechModelsResult, updaterResults };
    }, [CALLS, SNAPSHOT, SPEECH_MODELS_INFO, UPDATER_FIXTURES] as const);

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
    expect(updaterResults).toEqual([
      UPDATER_FIXTURES.idle,
      UPDATER_FIXTURES.available,
      UPDATER_FIXTURES.downloading,
      UPDATER_FIXTURES.readyToRestart,
    ]);

    // Nothing in Rust is left without a bridge function.
    expect([...rust.keys()].sort()).toEqual([...new Set(CALLS.map((c) => c.command))].sort());

    // The subscription listens for the event name the Rust worker emits.
    const listened = sent
      .filter((c) => c.command === 'plugin:event|listen')
      .map((c) => (c.args as { event: string }).event);
    expect(listened).toEqual([
      constant(src, 'DICTATION_EVENT'),
      constant(src, 'LEVEL_EVENT'),
      constant(src, 'UPDATER_EVENT'),
      'tauri://resize',
    ]);

    // Full screen is read through Tauri's window API, re-read on each resize; the latest answer wins and a failed read delivers nothing.
    expect(sent.find((c) => c.command === 'fullscreen')?.args).toEqual({ read: true, resized: [true, false, true] });
    const reads = sent.filter((c) => c.command === 'plugin:window|is_fullscreen');
    expect(reads).toHaveLength(6);
    for (const r of reads) expect(r.args).toEqual({ label: 'main' });

    expect(sent.find((c) => c.command === 'received')?.args).toEqual({
      received: [SNAPSHOT, 0.5, UPDATER_FIXTURES.available],
    });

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

  test('the browser mock routes updaterState, updaterAct and onUpdaterChanged through bridge.ts', async ({ page }) => {
    await open(page, { updater: 'stable' });
    await expect(page.locator('html')).toHaveAttribute('data-bridge', 'mock');
    const result = await page.evaluate(async () => {
      const url = '/src/lib/bridge.ts';
      const bridge = (await import(/* @vite-ignore */ url)) as {
        updaterState: () => Promise<{ status: { status: string }; offer: unknown }>;
        updaterAct: (action: string) => Promise<{ status: { status: string }; offer: unknown }>;
        onUpdaterChanged: (cb: (snap: { status: { status: string }; offer: unknown }) => void) => Promise<() => void>;
      };
      const seen: string[] = [];
      const unlisten = await bridge.onUpdaterChanged((snap) => seen.push(snap.status.status));
      const initial = await bridge.updaterState();
      const checking = await bridge.updaterAct('check');
      await new Promise((r) => setTimeout(r, 10));
      const settled = await bridge.updaterState();
      unlisten();
      return {
        initialStatus: initial.status.status,
        checkingStatus: checking.status.status,
        settledStatus: settled.status.status,
        seen,
      };
    });
    expect(result.initialStatus).toBe('idle');
    expect(result.checkingStatus).toBe('checking');
    expect(result.settledStatus).toBe('upToDate');
    expect(result.seen).toEqual(['checking', 'upToDate']);
  });
});
