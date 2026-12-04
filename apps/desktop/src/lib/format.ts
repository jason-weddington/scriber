// Display rules for the dictation screen. Pure functions, unit-tested in
// tests/unit/format.spec.ts.

import type { Action, CleanupBackend, Download, EntryEdit, EntryExport, EntryRename, EntryStatus, InputDevices, LibraryEntry, Phase, Snapshot, TermAdd, TermList, TermRemove } from './types';

/**
 * The actions the core accepts in each phase (crates/scriber-core/src/dictation.rs).
 * The window offers only the buttons controlsFor gives for the phase, except
 * New, which stays in the band, disabled, and Copy and Undo, which are offered
 * outside the recorder row (the transcript box and the status row); the core
 * refuses anything else anyway.
 */
export const LEGAL: Readonly<Record<Phase, readonly Action[]>> = {
  idle: ['new'],
  ready: ['record', 'discard'],
  recording: ['pause', 'done', 'discard'],
  paused: ['resume', 'done', 'discard'],
  transcribing: [],
  finished: ['new', 'discard', 'copy', 'accept', 'undoLearn'],
  failed: ['new', 'discard', 'retry'],
};

export type Control = { action: Action; label: string; rank: 'primary' | 'secondary' | 'quiet' };

const DISCARD: Control = { action: 'discard', label: 'Discard', rank: 'quiet' };

/** The buttons the recorder row offers in each phase, in DOM order. */
export const CONTROLS: Readonly<Record<Phase, readonly Control[]>> = {
  idle: [],
  ready: [{ action: 'record', label: 'Record', rank: 'primary' }, DISCARD],
  recording: [
    { action: 'pause', label: 'Pause', rank: 'primary' },
    { action: 'done', label: 'Done', rank: 'secondary' },
    DISCARD,
  ],
  paused: [
    { action: 'resume', label: 'Resume', rank: 'primary' },
    { action: 'done', label: 'Done', rank: 'secondary' },
    DISCARD,
  ],
  transcribing: [],
  finished: [DISCARD],
  failed: [{ action: 'retry', label: 'Retry', rank: 'primary' }, DISCARD],
};

/**
 * Record meeting: a secondary button beside Record in ready (Record keeps the
 * primary rank and Space; a meeting has no shortcut, so a stray Space never
 * records other people). Offered only where meetings can be recorded (the Mac
 * app, not the web build).
 */
export const MEETING_CONTROL: Control = { action: 'recordMeeting', label: 'Record meeting', rank: 'secondary' };

/** The buttons the recorder row offers in `phase`, with Record meeting after Record in ready when `meetings` can be recorded. */
export function controlsFor(phase: Phase, meetings = false): readonly Control[] {
  const row = CONTROLS[phase];
  return meetings && phase === 'ready' ? [row[0] as Control, MEETING_CONTROL, ...row.slice(1)] : row;
}

/** Whether the core accepts `action` in `phase`: the LEGAL table, plus Record meeting, which the core takes only in ready (outside its table). */
export function allowed(phase: Phase, action: Action): boolean {
  return action === 'recordMeeting' ? phase === 'ready' : LEGAL[phase].includes(action);
}

// ---- meetings ------------------------------------------------------------------

/** The line under the ready row's Record meeting. */
export const MEETING_HINT = "Works best with earphones: Scriber hears your microphone and the other apps' sound.";

/** The first-use consent notice before a meeting records (Settings.meetingConsent). */
export const MEETING_CONSENT = 'Recording others may require their consent. Let everyone in the meeting know you are recording.';

/** The meeting entry's notes pane while it has none and nothing says why. */
export const NO_NOTES_YET = 'This meeting has no notes yet.';

/**
 * Why meeting `id` has no notes: the core's entryStatus for it while the notes
 * are being written or after they failed (its sentence names the reason),
 * else NO_NOTES_YET.
 */
export function notesReason(status: EntryStatus | null, id: string): string {
  return status !== null && status.id === id && status.state !== 'done' ? status.text : NO_NOTES_YET;
}

/** A run of a notes line: its text, and whether it was between `**` marks. */
export interface NotesRun {
  text: string;
  bold: boolean;
}

/** One block of a meeting's notes, as the note view draws it. */
export type NotesBlock =
  | { kind: 'heading'; level: 4 | 5 | 6; runs: NotesRun[] }
  | { kind: 'list'; items: NotesRun[][] }
  | { kind: 'paragraph'; runs: NotesRun[] };

/** `text` split into runs at `**bold**` pairs; an unpaired `**` stays as it is. */
export function notesRuns(text: string): NotesRun[] {
  return text
    .split(/\*\*(.+?)\*\*/)
    .map((part, i) => ({ text: part, bold: i % 2 === 1 }))
    .filter((run) => run.text !== '');
}

const HEADING = /^(#{1,6})\s+(.*?)(?:\s+#+)?\s*$/;
const BULLET = /^\s*[-*+]\s+(.*)$/;

/**
 * A meeting's notes (Markdown, as the core accepts them) as blocks to draw:
 * `#` to `######` headings (shown as h4 to h6, under the pane's own h3: `#`
 * and `##` are h4), `-`, `*` or `+` bullets (consecutive ones one list),
 * `**bold**` runs, and every other non-blank line a paragraph (consecutive
 * lines joined by a space). It returns plain text only, which Svelte escapes
 * when it draws it: nothing in the notes is ever read as HTML.
 */
export function notesBlocks(markdown: string): NotesBlock[] {
  const blocks: NotesBlock[] = [];
  let open: NotesBlock | null = null;
  for (const line of markdown.replace(/\r\n?/g, '\n').split('\n')) {
    const heading = HEADING.exec(line);
    const bullet = BULLET.exec(line);
    if (line.trim() === '') {
      open = null;
    } else if (heading !== null) {
      const level = Math.min(6, Math.max(4, String(heading[1]).length + 2)) as 4 | 5 | 6;
      blocks.push({ kind: 'heading', level, runs: notesRuns(String(heading[2])) });
      open = null;
    } else if (bullet !== null) {
      const runs = notesRuns(String(bullet[1]).trim());
      if (open?.kind === 'list') open.items.push(runs);
      else {
        open = { kind: 'list', items: [runs] };
        blocks.push(open);
      }
    } else if (open?.kind === 'paragraph') {
      open.runs.push(...notesRuns(` ${line.trim()}`));
    } else {
      open = { kind: 'paragraph', runs: notesRuns(line.trim()) };
      blocks.push(open);
    }
  }
  return blocks;
}

/** Recorded time as m:ss (h:mm:ss from an hour), rounded down to the second. */
export function formatElapsed(ms: number): string {
  const total = Math.floor(Math.max(0, ms) / 1000);
  const s = String(total % 60).padStart(2, '0');
  const m = Math.floor(total / 60) % 60;
  const h = Math.floor(total / 3600);
  return h > 0 ? `${String(h)}:${String(m).padStart(2, '0')}:${s}` : `${String(m)}:${s}`;
}

/** The player's tooltip when an entry keeps no audio file (its controls are disabled). */
export const NO_AUDIO_TITLE = 'No audio was kept for this recording';

/** Shown in the entry's status row when its audio cannot be played. */
export const AUDIO_FAILED = "Could not play this recording's audio.";

/** The player's time: elapsed / total, each as formatElapsed shows it. */
export function playbackTime(elapsedMs: number, totalMs: number): string {
  return `${formatElapsed(elapsedMs)} / ${formatElapsed(totalMs)}`;
}

/** "1 part", "2 parts". */
export function parts(n: number): string {
  return `${String(n)} ${n === 1 ? 'part' : 'parts'}`;
}

/** The status line for a snapshot, with post-processing named by the cleanup `backend` (Claude sends the text off the Mac, so it says so). */
export function statusText(s: Snapshot, backend: CleanupBackend = 'ollama'): string {
  switch (s.phase) {
    case 'idle':
      return 'Click New to start a dictation.';
    case 'ready':
      return 'Click Record and start talking.';
    case 'recording':
      return s.notice ?? 'Recording. Pause to think, Done when you have said it all.';
    case 'paused':
      return s.pending > 0
        ? `Paused. Transcribing ${parts(s.pending)} while you think.`
        : `Paused after ${parts(s.segments)}. Resume when you are ready.`;
    case 'transcribing':
      if (s.postProcessing) return backend === 'claude' ? 'Post-processing with Claude…' : 'Post-processing with local AI…';
      return s.pending > 0 ? `Transcribing the last ${parts(s.pending)}…` : 'Transcribing…';
    case 'finished':
      return s.notice ?? 'The transcript is ready.';
    case 'failed':
      return 'The transcript is not ready.';
  }
}

/** The New button's tooltip: it is an icon, so its name and shortcut live here. */
export const NEW_TITLE = 'New (⌘N)';

/** The shown entry's trash button's tooltip, with its shortcut. */
export const DELETE_TITLE = 'Move to Trash (⌘⌫)';

/** The core's notice after a successful copy (`dictation::COPIED`). */
export const COPIED_NOTICE = 'Copied to the clipboard.';

/** How long "Copied to the clipboard." stays in a status row, in ms. */
export const COPIED_MS = 2500;

/** The status row's message after a delete, beside its Undo button. */
export const TRASHED_NOTICE = 'Moved to the Trash.';

/** How long a delete's Undo is offered, in ms; then the entries go on to the Trash. */
export const UNDO_MS = 8000;

/** Whether `message` is the core's "Moved N of M to the Trash: …" (`DictationError::PartlyTrashed`): some moved, so Undo is offered. */
export function partlyTrashed(message: string): boolean {
  return /^Moved \d+ of \d+ to the Trash: /.test(message);
}

/** The confirmation's question for `count` recordings. */
export function deleteQuestion(count: number): string {
  return count === 1 ? 'Move this recording to the Trash?' : `Move ${String(count)} recordings to the Trash?`;
}

/** Settings' line under the paste switch while macOS lets Scriber paste (Accessibility). */
export const PASTE_ALLOWED = 'Scriber has Accessibility permission to paste.';

/** Settings' line under the paste switch while it does not; Open System Settings… follows it. */
export const PASTE_NEEDS_PERMISSION = 'Scriber needs Accessibility permission to paste.';

/** The cleanup backends Settings offers, as [value, text]; the local one first, the default. */
export const CLEANUP_BACKENDS: readonly (readonly [CleanupBackend, string])[] = [
  ['ollama', 'Local AI (Ollama)'],
  ['claude', 'Claude (Sonnet, via the claude CLI)'],
];

/** Settings' line under the backend choice with the local backend. */
export const CLEANUP_LOCAL = 'Transcripts stay on this Mac.';

/** Settings' line under the backend choice with Claude: the one feature that sends text off the Mac. */
export const CLEANUP_CLAUDE = 'Transcripts are sent to Anthropic through your claude CLI. About $0.0025 per cleanup.';

/** The post-processing switch's label for `backend`. */
export function cleanupSwitch(backend: CleanupBackend): string {
  return backend === 'claude' ? 'Enable post-processing with Claude' : 'Enable post-processing with local AI (Ollama)';
}

/** The ages Settings offers for moving recordings to the Trash automatically, as [days, text]; 0 is off. */
export const TRASH_AFTER: readonly (readonly [number, string])[] = [
  [0, 'Off'],
  [30, '30 days'],
  [90, '90 days'],
  [365, '1 year'],
];

/**
 * The status row's text: the status, plus what a Copy learned. With
 * `copiedShown` false the bare copied notice has had its moment, so the row
 * says what it would without it (a notice with more to say, such as a keep
 * failure, stays). No layout shift: see AGENTS.md.
 */
export function statusLine(s: Snapshot, copiedShown = true, backend: CleanupBackend = 'ollama'): string {
  const shown = !copiedShown && s.notice === COPIED_NOTICE ? { ...s, notice: null } : s;
  return shown.phase === 'finished' && shown.learned.length > 0
    ? `${statusText(shown)} Learned: ${shown.learned.join(', ')}.`
    : statusText(shown, backend);
}

/** The alert the status row shows instead of the status text, if any: an action's error, a failed session's, why a meeting does not hear the others, the speech model's. */
export function statusAlert(s: Snapshot, actionError: string | null): string | null {
  if (actionError !== null) return actionError;
  if (s.phase === 'failed' && s.error !== null) return s.error;
  return s.othersError ?? s.modelError;
}

// ---- the microphone ------------------------------------------------------------------

/**
 * The microphone the control names: while recording, the one the core opened;
 * otherwise (paused included) the one the next Record or Resume will open: the
 * saved choice when the list has it, else the Mac default.
 */
export function activeMicrophone(snapshot: Snapshot, inputs: InputDevices | null, saved: string): string | null {
  if (snapshot.phase === 'recording' && snapshot.microphone !== null) return snapshot.microphone;
  if (inputs?.others.includes(saved)) return saved;
  return inputs?.defaultDevice ?? null;
}

/** The menu's first item: `Mac default (Jabra Evolve 65)`, or `Mac default` when there is none. */
export function defaultMicrophoneLabel(name: string | null): string {
  return name === null ? 'Mac default' : `Mac default (${name})`;
}

// ---- the input level waveform ------------------------------------------------

/** A bar's width in px. */
export const BAR_PX = 4;

/** The gap between bars in px. */
export const GAP_PX = 2;

/** The levels kept: 25.6 s at the core's 20 a second, more than the widest strip draws. */
export const MAX_BARS = 512;

/** How many bars fit a strip `width` px wide, at BAR_PX wide and GAP_PX apart. */
export function barCount(width: number): number {
  if (!Number.isFinite(width) || width <= 0) return 0;
  return Math.min(MAX_BARS, Math.floor((width + GAP_PX) / (BAR_PX + GAP_PX)));
}

/** `levels` with `level` added as the newest (last), keeping the newest MAX_BARS. */
export function pushLevel(levels: readonly number[], level: number): number[] {
  return [...levels, Math.min(1, Math.max(0, level))].slice(-MAX_BARS);
}

/** The `count` bars to draw, oldest first: the newest levels right-aligned, the empty slots at 0. */
export function bars(levels: readonly number[], count: number): number[] {
  if (count <= 0) return [];
  const recent = levels.slice(-count);
  return [...Array<number>(count - recent.length).fill(0), ...recent];
}

// ---- keyboard shortcuts --------------------------------------------------------

/** The parts of a KeyboardEvent a shortcut depends on. */
export type KeyPress = Pick<KeyboardEvent, 'key' | 'code' | 'metaKey' | 'ctrlKey' | 'altKey' | 'shiftKey'>;

/** Each action's shortcut, as `aria-keyshortcuts` names it and as the button shows it. */
export const SHORTCUTS: Readonly<Partial<Record<Action, { aria: string; hint: string }>>> = {
  new: { aria: 'Meta+N', hint: '⌘N' },
  record: { aria: 'Space', hint: 'Space' },
  pause: { aria: 'Space', hint: 'Space' },
  resume: { aria: 'Space', hint: 'Space' },
  done: { aria: 'Enter', hint: '⏎' },
};

/** The Settings shortcut, as `aria-keyshortcuts` names it and as the gear's tooltip shows it. */
export const SETTINGS_SHORTCUT = { aria: 'Meta+Comma', hint: '⌘,' };

/** The shown entry's Move to Trash shortcut, as `aria-keyshortcuts` names it and as its tooltip shows it. */
export const DELETE_SHORTCUT = { aria: 'Meta+Backspace', hint: '⌘⌫' };

/** Whether a key press is ⌘⌫ (and nothing else held): it asks to move the shown entry to the Trash. */
export function deletesEntry(press: KeyPress): boolean {
  return press.metaKey && !press.ctrlKey && !press.altKey && !press.shiftKey && press.key === 'Backspace';
}

/** Save's shortcut while a saved transcript is edited (⌘↩ saves too). */
export const SAVE_SHORTCUT = { aria: 'Meta+S', hint: '⌘S' } as const;

/** Cancel's shortcut while a saved transcript is edited. */
export const CANCEL_SHORTCUT = { aria: 'Escape', hint: 'esc' } as const;

/**
 * What a key press does while a saved transcript is edited: ⌘S or ⌘↩ (and
 * nothing else held) save, Escape (with nothing held) cancels, anything else
 * types or does what it does elsewhere.
 */
export function editKey(press: KeyPress): 'save' | 'cancel' | null {
  const onlyMeta = press.metaKey && !press.ctrlKey && !press.altKey && !press.shiftKey;
  if (onlyMeta && (press.key === 's' || press.key === 'S' || press.key === 'Enter')) return 'save';
  const nothing = !press.metaKey && !press.ctrlKey && !press.altKey && !press.shiftKey;
  return nothing && press.key === 'Escape' ? 'cancel' : null;
}

/** Whether a key press is ⌘, (and nothing else held): it opens Settings in every phase. */
export function opensSettings(press: KeyPress): boolean {
  return press.metaKey && !press.ctrlKey && !press.altKey && !press.shiftKey && press.key === ',';
}

/**
 * The action a key press asks for in `phase`, or null when it asks for none
 * or for one the phase does not allow. ⌘N is New everywhere; Space (Record,
 * Pause, Resume) and Return (Done) only outside text fields (`inText`), where
 * they type.
 */
export function shortcut(press: KeyPress, phase: Phase, inText: boolean): Action | null {
  const modifiers = [press.metaKey, press.ctrlKey, press.altKey, press.shiftKey];
  let action: Action | null = null;
  if (press.metaKey && modifiers.filter(Boolean).length === 1 && press.key.toLowerCase() === 'n') action = 'new';
  else if (modifiers.some(Boolean) || inText) action = null;
  else if (press.key === ' ') action = phase === 'ready' ? 'record' : phase === 'recording' ? 'pause' : 'resume';
  else if (press.key === 'Enter') action = 'done';
  return action !== null && allowed(phase, action) ? action : null;
}

// ---- the global toggle shortcut ---------------------------------------------------

/**
 * The shortcut a fresh install uses (crates/scriber-core/src/menubar.rs): ⌥⌘D,
 * which is also macOS's own Dock hide/show chord, so Settings can change it.
 */
export const DEFAULT_TOGGLE_SHORTCUT = 'Opt+Cmd+D';

/** The pause key a fresh install uses (crates/scriber-core/src/menubar.rs): ⌥⌘P. */
export const DEFAULT_PAUSE_SHORTCUT = 'Opt+Cmd+P';

/** Scriber's modifiers, in the order the core and the glyphs list them. */
const MODIFIERS = ['Ctrl', 'Opt', 'Shift', 'Cmd'] as const;
type Modifier = (typeof MODIFIERS)[number];

/** Each modifier as the Mac's glyph. */
const GLYPHS: Readonly<Record<Modifier, string>> = { Ctrl: '⌃', Opt: '⌥', Shift: '⇧', Cmd: '⌘' };

/** Each modifier as an `aria-keyshortcuts` name. */
const ARIA: Readonly<Record<Modifier, string>> = { Ctrl: 'Control', Opt: 'Alt', Shift: 'Shift', Cmd: 'Meta' };

/** The keys after the modifiers, as the Mac writes them. */
const KEY_GLYPHS: Readonly<Record<string, string>> = { Tab: '⇥', Return: '↩', Escape: '⎋', Space: 'Space' };

/** A shortcut in Scriber's canonical form, split into its parts. */
interface ParsedShortcut {
  /** The modifiers, in the order they were written. */
  mods: Modifier[];
  /** The key token. */
  key: string;
}

/** Whether `token` is one of the keys Scriber's form accepts. */
function isKeyToken(token: string): boolean {
  return (
    /^[A-Z]$/.test(token) ||
    /^F([1-9]|1[0-9])$/.test(token) ||
    ['Space', 'Tab', 'Return', 'Escape'].includes(token)
  );
}

/**
 * Scriber's canonical shortcut, parsed exactly as `menubar::accelerator`
 * accepts it (crates/scriber-core/src/menubar.rs): `+`-joined tokens, zero to
 * four modifiers out of Ctrl, Opt, Shift and Cmd (no repeats), then one key
 * (A..Z, F1..F19, Space, Tab, Return, Escape), with ⌥ or ⌘ required; null
 * otherwise.
 */
function parseShortcut(value: string): ParsedShortcut | null {
  const tokens = value.split('+');
  if (tokens.length < 2 || tokens.length > 5) return null;
  const key = tokens.at(-1) ?? '';
  if (!isKeyToken(key)) return null;
  const mods: Modifier[] = [];
  for (const token of tokens.slice(0, -1)) {
    const mod = MODIFIERS.find((name) => name === token);
    if (mod === undefined || mods.includes(mod)) return null;
    mods.push(mod);
  }
  if (!mods.includes('Opt') && !mods.includes('Cmd')) return null;
  return { mods, key };
}

/** Whether `value` is a shortcut in Scriber's canonical form (the core's accept rule). */
export function isShortcut(value: string): boolean {
  return parseShortcut(value) !== null;
}

/**
 * The shortcut as the button shows it: modifiers in the fixed order Ctrl, Opt,
 * Shift, Cmd as ⌃⌥⇧⌘, then the key (`⇥`, `↩`, `⎋`, `Space`, or a bare letter or
 * `F<n>`); '' when it is not in Scriber's form.
 */
export function shortcutGlyphs(value: string): string {
  const parsed = parseShortcut(value);
  if (parsed === null) return '';
  return (
    MODIFIERS.filter((mod) => parsed.mods.includes(mod))
      .map((mod) => GLYPHS[mod])
      .join('') + (KEY_GLYPHS[parsed.key] ?? parsed.key)
  );
}

/**
 * The shortcut as `aria-keyshortcuts` names it: `Control`, `Alt`, `Shift` and
 * `Meta` in the fixed order Ctrl, Opt, Shift, Cmd, then the key unchanged;
 * '' when it is not in Scriber's form.
 */
export function shortcutAria(value: string): string {
  const parsed = parseShortcut(value);
  if (parsed === null) return '';
  return [...MODIFIERS.filter((mod) => parsed.mods.includes(mod)).map((mod) => ARIA[mod]), parsed.key].join('+');
}

/** What a key press means while the settings capture a new toggle shortcut. */
export type Capture =
  | { kind: 'shortcut'; value: string }
  | { kind: 'cancel' }
  | { kind: 'needsModifier' }
  | { kind: 'badKey' };

/** The key `code` stands for, or null when it cannot be a shortcut's key. */
function keyFromCode(code: string): string | null {
  const letter = /^Key([A-Z])$/.exec(code);
  if (letter !== null) return letter[1] ?? null;
  if (/^F([1-9]|1[0-9])$/.test(code)) return code;
  return { Space: 'Space', Tab: 'Tab', Enter: 'Return' }[code] ?? null;
}

/**
 * The shortcut a key press captures. It reads `press.code`, never `press.key`,
 * so macOS's Option-chord characters cannot leak in: Escape cancels whatever
 * is held, a letter, F1..F19, Space, Tab or Return is the key (with ⌥ or ⌘
 * held), and anything else is refused.
 */
export function captureShortcut(press: KeyPress): Capture {
  if (press.code === 'Escape') return { kind: 'cancel' };
  const key = keyFromCode(press.code);
  if (key === null) return { kind: 'badKey' };
  if (!press.altKey && !press.metaKey) return { kind: 'needsModifier' };
  const held: [boolean, Modifier][] = [
    [press.ctrlKey, 'Ctrl'],
    [press.altKey, 'Opt'],
    [press.shiftKey, 'Shift'],
    [press.metaKey, 'Cmd'],
  ];
  return { kind: 'shortcut', value: [...held.filter(([on]) => on).map(([, mod]) => mod), key].join('+') };
}

// ---- the speech model's download --------------------------------------------------

const UNITS = ['B', 'kB', 'MB', 'GB', 'TB'] as const;

/** Bytes like Finder: powers of 1000, one decimal below 10, 999.6 MB carried to "1 GB". */
export function formatBytes(bytes: number): string {
  for (let unit = 0; ; unit++) {
    const value = bytes / 1000 ** unit;
    const shown = unit > 0 && value < 10 ? Math.round(value * 10) / 10 : Math.round(value);
    if (shown < 1000 || unit === UNITS.length - 1) return `${String(shown)} ${UNITS[unit] ?? ''}`;
  }
}

/** Whole percent received, never past 100. */
export function percent(d: Download): number {
  return d.totalBytes > 0 ? Math.min(100, Math.floor((d.receivedBytes * 100) / d.totalBytes)) : 0;
}

/** The download's line: why Record waits, and how far it has got. */
export function downloadText(d: Download): string {
  return `Downloading the speech model, needed once: ${String(percent(d))}% (${formatBytes(d.receivedBytes)} of ${formatBytes(d.totalBytes)}). Record works when it is done.`;
}

// ---- the library drawer ------------------------------------------------------------

/** The drawer's default width in px (crates/scriber-core/src/settings.rs). */
export const LIBRARY_WIDTH_DEFAULT = 220;

/** The narrowest the drawer may be, in px. */
export const LIBRARY_WIDTH_MIN = 110;

/** The widest the drawer may be, in px. */
export const LIBRARY_WIDTH_MAX = 440;

// ---- the silence split ---------------------------------------------------------

/** The shortest silence split kept, in ms (crates/scriber-core/src/settings.rs SILENCE_SPLIT_MIN_MS). */
export const SILENCE_SPLIT_MIN_MS = 1000;

/** The longest silence split kept, in ms (crates/scriber-core/src/settings.rs SILENCE_SPLIT_MAX_MS). */
export const SILENCE_SPLIT_MAX_MS = 10000;

/** How far an arrow key moves the drawer's edge, in px. */
export const LIBRARY_WIDTH_STEP = 10;

/** `px` rounded to a whole number of px and held to the allowed range; the bridge's u64 refuses a fraction. */
export function clampLibraryWidth(px: number): number {
  return Math.min(LIBRARY_WIDTH_MAX, Math.max(LIBRARY_WIDTH_MIN, Math.round(px)));
}

const TITLE = /^\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}$/;

/**
 * The day group a library entry belongs to, from its title (local time,
 * `YYYY-MM-DD HH:MM:SS`) and `now`'s local date: Today, Yesterday, `Oct 26`
 * (with the year when it is not now's), or Earlier for a title that is not
 * well formed. Field ranges are not checked: the parts go to `new Date`.
 */
export function dayLabel(title: string, now: Date): string {
  if (!TITLE.test(title)) return 'Earlier';
  const [y = 0, m = 0, d = 0] = title.slice(0, 10).split('-').map(Number);
  const day = new Date(y, m - 1, d);
  const same = (a: Date, b: Date): boolean =>
    a.getFullYear() === b.getFullYear() && a.getMonth() === b.getMonth() && a.getDate() === b.getDate();
  if (same(day, now)) return 'Today';
  if (same(day, new Date(now.getFullYear(), now.getMonth(), now.getDate() - 1))) return 'Yesterday';
  return day.toLocaleDateString('en-US', {
    month: 'short',
    day: 'numeric',
    ...(day.getFullYear() === now.getFullYear() ? {} : { year: 'numeric' }),
  });
}

/** The title's time as `9:44 AM` (an ASCII space; Intl would put U+202F there), or a malformed title unchanged. */
export function timeLabel(title: string): string {
  if (!TITLE.test(title)) return title;
  const [hh, mm] = title.slice(11, 16).split(':');
  const h = Number(hh);
  return `${String(h % 12 || 12)}:${mm ?? ''} ${h < 12 ? 'AM' : 'PM'}`;
}

/** A row's text: its summary, or `Untitled recording` when that is blank. */
export function rowSummary(summary: string): string {
  return summary.trim() === '' ? 'Untitled recording' : summary;
}

/** Rust's `char::is_whitespace` (Unicode White_Space), for trimming like the core. */
const TRAILING_SPACE = /[\t-\r \u0085\u00a0\u1680\u2000-\u200a\u2028\u2029\u202f\u205f\u3000]+$/u;

/** The core's Markdown for an entry (`library::markdown`): its name as a `#` heading, a blank line, the transcript without trailing whitespace, one final newline. */
export function entryMarkdown(name: string, transcript: string): string {
  return `# ${name}\n\n${transcript.replace(TRAILING_SPACE, '')}\n`;
}

/** The file name Export… suggests for an entry named `name`: the name without `/` or `:` (each a `-`), at most 100 characters, without trailing dots or spaces, then `.md`; `Recording.md` when nothing is left. */
export function exportFileName(name: string): string {
  const base = Array.from(name.replace(/[/:]/g, '-').trim()).slice(0, 100).join('').replace(/[.\s]+$/u, '');
  return `${base === '' ? 'Recording' : base}.md`;
}

/** The shown entry's status after Export…: the file's name, from the path written (or the web build's file name). */
export function exportedNotice(path: string): string {
  return `Exported to ${path.slice(path.lastIndexOf('/') + 1)}.`;
}

/** `renameEntry`'s text: an EntryRename as JSON. */
export function renameRequest(id: string, name: string): string {
  return JSON.stringify({ id, name } satisfies EntryRename);
}

/** `editEntry`'s text: an EntryEdit as JSON. */
export function editRequest(id: string, text: string): string {
  return JSON.stringify({ id, text } satisfies EntryEdit);
}

/** `addTerm`'s text: a TermAdd as JSON. */
export function termAddRequest(list: TermList, term: string, spoken: string): string {
  return JSON.stringify({ list, term, spoken } satisfies TermAdd);
}

/** `removeTerm`'s text: a TermRemove as JSON. */
export function termRemoveRequest(list: TermList, term: string): string {
  return JSON.stringify({ list, term } satisfies TermRemove);
}

/** `showChanges`'s text for the finished session's changes (an entry's are asked for by its id). */
export const SESSION_CHANGES = 'session';

/** `exportEntry`'s text: an EntryExport as JSON. */
export function exportRequest(id: string, path: string): string {
  return JSON.stringify({ id, path } satisfies EntryExport);
}

/** `entries` grouped by day label, in list order, the groups in order of first appearance. */
export function groupByDay(entries: LibraryEntry[], now: Date): { label: string; entries: LibraryEntry[] }[] {
  const groups: { label: string; entries: LibraryEntry[] }[] = [];
  for (const entry of entries) {
    const label = dayLabel(entry.title, now);
    const group = groups.find((g) => g.label === label);
    if (group === undefined) groups.push({ label, entries: [entry] });
    else group.entries.push(entry);
  }
  return groups;
}

/** The last component of `path` (split on `/` only), or the whole path when it has none. */
export function fileName(path: string): string {
  const name = path.slice(path.lastIndexOf('/') + 1);
  return name === '' ? path : name;
}
