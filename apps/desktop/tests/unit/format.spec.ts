import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';

import { expect, test } from '@playwright/test';

import {
  activeMicrophone,
  allowed,
  defaultMicrophoneLabel,
  BAR_PX,
  barCount,
  GAP_PX,
  MAX_BARS,
  bars,
  clampLibraryWidth,
  dayLabel,
  groupByDay,
  rowSummary,
  timeLabel,
  downloadText,
  fileName,
  captureShortcut,
  controlsFor,
  DEFAULT_TOGGLE_SHORTCUT,
  formatBytes,
  formatElapsed,
  NO_AUDIO_TITLE,
  playbackTime,
  type KeyPress,
  LEGAL,
  opensSettings,
  parts,
  percent,
  pushLevel,
  shortcut,
  SETTINGS_SHORTCUT,
  SHORTCUTS,
  isShortcut,
  shortcutAria,
  shortcutGlyphs,
  statusText,
  statusLine,
  COPIED_MS,
  COPIED_NOTICE,
  NEW_TITLE,
  statusAlert,
  DELETE_SHORTCUT,
  DELETE_TITLE,
  deletesEntry,
  entryMarkdown,
  exportedNotice,
  exportFileName,
  exportRequest,
  renameRequest,
  MEETING_CONSENT,
  MEETING_CONTROL,
  MEETING_HINT,
  NO_NOTES_YET,
  notesBlocks,
  notesReason,
  notesRuns,
} from '../../src/lib/format';
import type { InputDevices, LibraryEntry, Phase, Snapshot } from '../../src/lib/types';

const base: Snapshot = {
  revision: 1,
  phase: 'idle',
  recordedMs: 0,
  segments: 0,
  pending: 0,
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

test('recorded time reads m:ss, then h:mm:ss, rounded down', () => {
  const cases: [number, string][] = [
    [0, '0:00'],
    [999, '0:00'],
    [1_000, '0:01'],
    [59_999, '0:59'],
    [60_000, '1:00'],
    [75_500, '1:15'],
    [3_599_999, '59:59'],
    [3_600_000, '1:00:00'],
    [3_725_000, '1:02:05'],
    [-5, '0:00'],
  ];
  for (const [ms, want] of cases) expect(formatElapsed(ms), String(ms)).toBe(want);
  expect(playbackTime(1_500, 3_000), 'the player: elapsed / total').toBe('0:01 / 0:03');
  expect(playbackTime(0, 3_723_000)).toBe('0:00 / 1:02:03');
  expect(NO_AUDIO_TITLE).toBe('No audio was kept for this recording');
});

test('parts are counted in words', () => {
  expect(parts(1)).toBe('1 part');
  expect(parts(0)).toBe('0 parts');
  expect(parts(3)).toBe('3 parts');
});

test('the buttons follow the legal actions per phase', () => {
  expect(allowed('idle', 'new')).toBe(true);
  expect(allowed('idle', 'record')).toBe(false);
  expect(allowed('transcribing', 'discard')).toBe(false);
  for (const phase of Object.keys(LEGAL) as Phase[]) {
    for (const action of LEGAL[phase]) expect(allowed(phase, action), `${phase} ${action}`).toBe(true);
  }
});

test('the recorder row offers exactly these controls in each phase', () => {
  const record = { action: 'record', label: 'Record', rank: 'primary' };
  const pause = { action: 'pause', label: 'Pause', rank: 'primary' };
  const resume = { action: 'resume', label: 'Resume', rank: 'primary' };
  const done = { action: 'done', label: 'Done', rank: 'secondary' };
  const retry = { action: 'retry', label: 'Retry', rank: 'primary' };
  const discard = { action: 'discard', label: 'Discard', rank: 'quiet' };
  const table: Record<Phase, object[]> = {
    idle: [],
    ready: [record, discard],
    recording: [pause, done, discard],
    paused: [resume, done, discard],
    transcribing: [],
    finished: [discard],
    failed: [retry, discard],
  };
  for (const phase of Object.keys(table) as Phase[]) {
    expect(controlsFor(phase), phase).toEqual(table[phase]);
    const offered = controlsFor(phase).map((c) => c.action).sort();
    const legal = LEGAL[phase].filter((a) => a !== 'new' && a !== 'copy' && a !== 'accept' && a !== 'undoLearn').sort();
    expect(offered, phase).toEqual(legal);
  }
});

test('the status line says what to do next in every phase', () => {
  const cases: [Partial<Snapshot>, string][] = [
    [{ phase: 'idle' }, 'Click New to start a dictation.'],
    [{ phase: 'ready' }, 'Click Record and start talking.'],
    [{ phase: 'recording' }, 'Recording. Pause to think, Done when you have said it all.'],
    [{ phase: 'recording', notice: 'Gone Mic is not available.' }, 'Gone Mic is not available.'],
    [{ phase: 'paused', segments: 2, pending: 1 }, 'Paused. Transcribing 1 part while you think.'],
    [{ phase: 'paused', segments: 2, pending: 0 }, 'Paused after 2 parts. Resume when you are ready.'],
    [{ phase: 'transcribing', pending: 2 }, 'Transcribing the last 2 parts…'],
    [{ phase: 'transcribing', pending: 0 }, 'Transcribing…'],
    [{ phase: 'transcribing', pending: 0, postProcessing: true }, 'Post-processing with local AI…'],
    [{ phase: 'transcribing', pending: 2, postProcessing: true }, 'Post-processing with local AI…'],
    [{ phase: 'finished', postProcessing: true }, 'The transcript is ready.'],
    [{ phase: 'finished', notice: 'Copied to the clipboard.' }, 'Copied to the clipboard.'],
    [{ phase: 'finished', notice: null }, 'The transcript is ready.'],
    [{ phase: 'failed', error: 'Part 1 of 1 could not be transcribed.' }, 'The transcript is not ready.'],
  ];
  for (const [patch, want] of cases) expect(statusText({ ...base, ...patch }), JSON.stringify(patch)).toBe(want);
  const cleaning = { ...base, phase: 'transcribing' as const, postProcessing: true };
  expect(statusText(cleaning, 'claude'), 'Claude is named, never local AI').toBe('Post-processing with Claude…');
  expect(statusText(cleaning, 'ollama')).toBe('Post-processing with local AI…');
});

test('the bar geometry is 4 px bars 2 px apart, at most 512 levels', () => {
  expect([BAR_PX, GAP_PX, MAX_BARS]).toEqual([4, 2, 512]);
});

test('barCount is how many 6 px slots fit the width', () => {
  const cases: [number, number][] = [
    [0, 0],
    [1, 0],
    [3, 0],
    [4, 1],
    [9, 1],
    [10, 2],
    [488, 81],
    [568, 95],
    [928, 155],
    [100000, 512],
    [-10, 0],
    [NaN, 0],
    [Infinity, 0],
  ];
  for (const [width, want] of cases) expect(barCount(width), String(width)).toBe(want);
});

test('the waveform keeps the newest MAX_BARS levels, newest last, clamped to 0..1', () => {
  expect(pushLevel([], 0.5)).toEqual([0.5]);
  expect(pushLevel([0.1, 0.2], 0.3)).toEqual([0.1, 0.2, 0.3]);
  expect(pushLevel([], 1.5)).toEqual([1]);
  expect(pushLevel([], -0.2)).toEqual([0]);
  const full = Array.from({ length: MAX_BARS }, (_, i) => i / 1000);
  const next = pushLevel(full, 0.9);
  expect(next.length).toBe(MAX_BARS);
  expect(next[0]).toBe(0.001);
  expect(next.at(-1)).toBe(0.9);
});

test('the bars are the newest count levels right-aligned, the empty slots at 0', () => {
  expect(bars([], 5)).toEqual([0, 0, 0, 0, 0]);
  expect(bars([0.2, 0.7], 4)).toEqual([0, 0, 0.2, 0.7]);
  expect(bars([0, 1, 2, 3, 4, 5], 3)).toEqual([3, 4, 5]);
  expect(bars([0.2, 0.7], 0)).toEqual([]);
  expect(bars([0.2, 0.7], -1)).toEqual([]);
});

const press = (key: string, mods: Partial<KeyPress> = {}): KeyPress => ({
  key,
  code: '',
  metaKey: false,
  ctrlKey: false,
  altKey: false,
  shiftKey: false,
  ...mods,
});

test('Space records, pauses and resumes; Return finishes; each only where the core allows it', () => {
  const space = press(' ');
  const enter = press('Enter');
  const want: Record<Phase, [string | null, string | null]> = {
    idle: [null, null],
    ready: ['record', null],
    recording: ['pause', 'done'],
    paused: ['resume', 'done'],
    transcribing: [null, null],
    finished: [null, null],
    failed: [null, null],
  };
  for (const phase of Object.keys(want) as Phase[]) {
    expect([shortcut(space, phase, false), shortcut(enter, phase, false)], phase).toEqual(want[phase]);
  }
});

test('Space and Return type in a text field, and only bare keys count', () => {
  expect(shortcut(press(' '), 'ready', true)).toBeNull();
  expect(shortcut(press('Enter'), 'recording', true)).toBeNull();
  for (const mod of ['metaKey', 'ctrlKey', 'altKey', 'shiftKey'] as const) {
    expect(shortcut(press(' ', { [mod]: true }), 'ready', false), mod).toBeNull();
    expect(shortcut(press('Enter', { [mod]: true }), 'paused', false), mod).toBeNull();
  }
  expect(shortcut(press('a'), 'ready', false)).toBeNull();
  expect(shortcut(press('n'), 'idle', false)).toBeNull();
});

test('Command-N is New wherever New is allowed, even in a text field', () => {
  const cmdN = press('n', { metaKey: true });
  expect(shortcut(cmdN, 'idle', false)).toBe('new');
  expect(shortcut(cmdN, 'finished', true)).toBe('new');
  expect(shortcut(press('N', { metaKey: true }), 'failed', false)).toBe('new');
  expect(shortcut(cmdN, 'recording', false)).toBeNull();
  expect(shortcut(press('n', { metaKey: true, shiftKey: true }), 'idle', false)).toBeNull();
  expect(shortcut(press('n', { ctrlKey: true }), 'idle', false)).toBeNull();
  expect(shortcut(press('m', { metaKey: true }), 'idle', false)).toBeNull();
});

test('each shortcut names its key for assistive tech and shows a hint', () => {
  expect(SHORTCUTS).toEqual({
    new: { aria: 'Meta+N', hint: '⌘N' },
    record: { aria: 'Space', hint: 'Space' },
    pause: { aria: 'Space', hint: 'Space' },
    resume: { aria: 'Space', hint: 'Space' },
    done: { aria: 'Enter', hint: '⏎' },
  });
});

test('sizes read like Finder: powers of 1000, one decimal below 10', () => {
  const cases: [number, string][] = [
    [0, '0 B'],
    [999, '999 B'],
    [1_000, '1 kB'],
    [1_500, '1.5 kB'],
    [12_345, '12 kB'],
    [999_600_000, '1 GB'],
    [680_000_000, '680 MB'],
    [1_624_555_275, '1.6 GB'],
    [9_960_000_000, '10 GB'],
    [5e15, '5000 TB'],
  ];
  for (const [bytes, want] of cases) expect(formatBytes(bytes), String(bytes)).toBe(want);
});

test('the download shows whole percent and bytes, and why Record waits', () => {
  expect(percent({ receivedBytes: 0, totalBytes: 100 })).toBe(0);
  expect(percent({ receivedBytes: 999, totalBytes: 1000 })).toBe(99);
  expect(percent({ receivedBytes: 1000, totalBytes: 1000 })).toBe(100);
  expect(percent({ receivedBytes: 2000, totalBytes: 1000 })).toBe(100);
  expect(percent({ receivedBytes: 5, totalBytes: 0 })).toBe(0);
  expect(downloadText({ receivedBytes: 680_000_000, totalBytes: 1_624_555_275 })).toBe(
    'Downloading the speech model, needed once: 41% (680 MB of 1.6 GB). Record works when it is done.',
  );
});

// ---- the library drawer -------------------------------------------------------------

test('clampLibraryWidth rounds to whole px within 110 to 440', () => {
  for (const [px, want] of [[109.4, 110], [110, 110], [220.5, 221], [440, 440], [441, 440]] as const) {
    expect(clampLibraryWidth(px), String(px)).toBe(want);
  }
});

test('dayLabel names the day from the title and the local date', () => {
  const now = new Date(2026, 9, 30, 12, 0);
  const cases: [string, string][] = [
    ['2026-10-30 12:00:00', 'Today'],
    ['2026-10-30 00:00:00', 'Today'],
    ['2026-10-30 23:59:59', 'Today'],
    ['2026-10-29 18:00:00', 'Yesterday'],
    ['2026-10-28 18:00:00', 'Oct 28'],
    ['2025-12-31 09:00:00', 'Dec 31, 2025'],
    ['2026-10-31 09:00:00', 'Oct 31'],
    ['2026-13-45 00:00:00', 'Feb 14, 2027'],
    ['not a title', 'Earlier'],
    ['2026-10-30 12:00', 'Earlier'],
    ['', 'Earlier'],
  ];
  for (const [title, want] of cases) expect(dayLabel(title, now), title).toBe(want);
  expect(dayLabel('2026-10-31 08:00:00', new Date(2026, 10, 1, 9, 0)), 'across a month').toBe('Yesterday');
  expect(dayLabel('2026-12-31 08:00:00', new Date(2027, 0, 1, 9, 0)), 'across a year').toBe('Yesterday');
});

test('timeLabel is a 12-hour clock with an ASCII space', () => {
  const cases: [string, string][] = [
    ['2026-10-26 09:44:12', '9:44 AM'],
    ['2026-10-26 00:05:00', '12:05 AM'],
    ['2026-10-26 11:59:59', '11:59 AM'],
    ['2026-10-26 12:00:00', '12:00 PM'],
    ['2026-10-26 13:07:00', '1:07 PM'],
    ['2026-10-26 23:59:00', '11:59 PM'],
    ['2026-10-26 25:00:00', '1:00 PM'],
    ['whenever', 'whenever'],
  ];
  for (const [title, want] of cases) expect(timeLabel(title), title).toBe(want);
});

test('rowSummary falls back for a blank summary', () => {
  expect(rowSummary('')).toBe('Untitled recording');
  expect(rowSummary('   ')).toBe('Untitled recording');
  expect(rowSummary('A note.')).toBe('A note.');
});

test('groupByDay groups by label in order of first appearance', () => {
  const now = new Date(2026, 9, 30, 12, 0);
  const e = (id: string, title: string): LibraryEntry => ({ id, title, summary: id, audio: null, raw: false, kind: 'dictation', notes: null });
  expect(groupByDay([], now)).toEqual([]);
  const a = e('a', '2026-10-30 10:00:00');
  const b = e('b', '2026-10-29 10:00:00');
  const c = e('c', '2026-10-30 09:00:00');
  const d = e('d', 'odd');
  const f = e('f', 'also odd');
  expect(groupByDay([a, b, c, d, f], now)).toEqual([
    { label: 'Today', entries: [a, c] },
    { label: 'Yesterday', entries: [b] },
    { label: 'Earlier', entries: [d, f] },
  ]);
});

test('the microphone named is the one open while recording, else the one the next start opens', () => {
  const inputs: InputDevices = { defaultDevice: 'Jabra Evolve 65', others: ['AirPods Pro', 'MacBook Pro Microphone'] };
  const live: Snapshot = { ...base, phase: 'recording', microphone: 'Jabra Evolve 65' };
  expect(activeMicrophone(live, inputs, 'AirPods Pro'), 'recording: what is open').toBe('Jabra Evolve 65');
  expect(activeMicrophone({ ...live, microphone: null }, inputs, 'AirPods Pro'), 'recording, none known').toBe('AirPods Pro');
  const paused: Snapshot = { ...live, phase: 'paused' };
  expect(activeMicrophone(paused, inputs, 'AirPods Pro'), 'paused: the next choice').toBe('AirPods Pro');
  expect(activeMicrophone(paused, inputs, ''), 'paused: the default').toBe('Jabra Evolve 65');
  expect(activeMicrophone({ ...base, phase: 'ready' }, inputs, 'Gone Mic'), 'a saved name not listed').toBe('Jabra Evolve 65');
  expect(activeMicrophone({ ...base, phase: 'ready' }, null, 'AirPods Pro'), 'no list yet').toBeNull();
  expect(activeMicrophone({ ...base, phase: 'ready' }, { defaultDevice: null, others: [] }, ''), 'no device').toBeNull();
});

test('the menu names the Mac default with its device', () => {
  expect(defaultMicrophoneLabel('Jabra Evolve 65')).toBe('Mac default (Jabra Evolve 65)');
  expect(defaultMicrophoneLabel(null)).toBe('Mac default');
});

test('fileName shows the last path component, never blank', () => {
  expect(fileName('/mock/data/vocabulary.txt')).toBe('vocabulary.txt');
  expect(fileName('terms.txt')).toBe('terms.txt');
  expect(fileName('')).toBe('');
  expect(fileName('/')).toBe('/');
  expect(fileName('/x/dir/')).toBe('/x/dir/');
  expect(fileName('/a b/my terms.txt')).toBe('my terms.txt');
  expect(fileName('/x/a\\b.txt')).toBe('a\\b.txt');
});

test('⌘, opens Settings, and only ⌘, alone', () => {
  expect(opensSettings(press(',', { metaKey: true }))).toBe(true);
  expect(opensSettings(press(','))).toBe(false);
  expect(opensSettings(press(',', { ctrlKey: true }))).toBe(false);
  expect(opensSettings(press('.', { metaKey: true }))).toBe(false);
  expect(opensSettings(press('n', { metaKey: true }))).toBe(false);
  for (const mod of ['ctrlKey', 'altKey', 'shiftKey'] as const) {
    expect(opensSettings(press(',', { metaKey: true, [mod]: true })), mod).toBe(false);
  }
});

test('⌘, is no dictation shortcut in any phase', () => {
  const phases: Phase[] = ['idle', 'ready', 'recording', 'paused', 'transcribing', 'finished', 'failed'];
  for (const phase of phases) {
    for (const inText of [true, false]) {
      expect(shortcut(press(',', { metaKey: true }), phase, inText), `${phase} ${String(inText)}`).toBeNull();
    }
  }
});

test('the Settings shortcut is named and shown as ⌘,', () => {
  expect(SETTINGS_SHORTCUT).toEqual({ aria: 'Meta+Comma', hint: '⌘,' });
});

test('the status line adds what a Copy learned, only when finished', () => {
  const fin: Snapshot = { ...base, phase: 'finished', notice: 'Copied to the clipboard.', learned: ['tightbeam', 'Scriber'] };
  expect(statusLine(fin)).toBe('Copied to the clipboard. Learned: tightbeam, Scriber.');
  expect(statusLine({ ...fin, learned: [] })).toBe('Copied to the clipboard.');
  const rec: Snapshot = { ...fin, phase: 'recording', notice: null };
  expect(statusLine(rec)).toBe(statusText(rec));
});

test('once the copied notice has had its moment the status line says what it would without it', () => {
  const fin: Snapshot = { ...base, phase: 'finished', notice: COPIED_NOTICE, learned: ['tightbeam'] };
  expect(COPIED_NOTICE).toBe('Copied to the clipboard.');
  expect(COPIED_MS).toBe(2500);
  expect(NEW_TITLE).toBe(`New (${String(SHORTCUTS.new?.hint)})`);
  expect(statusLine(fin, true)).toBe('Copied to the clipboard. Learned: tightbeam.');
  expect(statusLine(fin, false)).toBe('The transcript is ready. Learned: tightbeam.');
  expect(statusLine({ ...fin, learned: [] }, false)).toBe('The transcript is ready.');
  const more = { ...fin, notice: 'Copied to the clipboard. Could not keep troubleshooting audio: disk full.' };
  expect(statusLine(more, false), 'a notice with more to say stays').toBe(`${more.notice} Learned: tightbeam.`);
  const rec: Snapshot = { ...fin, phase: 'recording', notice: COPIED_NOTICE };
  expect(statusLine(rec, false)).toBe('Recording. Pause to think, Done when you have said it all.');
});

test('the recorder row offers Record meeting beside Record in ready, only where meetings can be recorded', () => {
  const ready = controlsFor('ready', true);
  expect(ready.map((c) => c.label)).toEqual(['Record', 'Record meeting', 'Discard']);
  expect(ready[1]).toEqual(MEETING_CONTROL);
  expect(MEETING_CONTROL).toEqual({ action: 'recordMeeting', label: 'Record meeting', rank: 'secondary' });
  expect(controlsFor('ready', false), 'the web build offers no meeting').toEqual(controlsFor('ready'));
  expect(controlsFor('ready').map((c) => c.label)).toEqual(['Record', 'Discard']);
  for (const phase of ['idle', 'recording', 'paused', 'transcribing', 'finished', 'failed'] as Phase[]) {
    expect(controlsFor(phase, true), phase).toEqual(controlsFor(phase));
  }
  expect(SHORTCUTS.recordMeeting, 'a meeting has no shortcut, so Space never records other people').toBeUndefined();
});

test('Record meeting is allowed only in ready, like the core (outside its LEGAL table)', () => {
  for (const phase of Object.keys(LEGAL) as Phase[]) {
    expect(allowed(phase, 'recordMeeting'), phase).toBe(phase === 'ready');
    expect(LEGAL[phase], phase).not.toContain('recordMeeting');
  }
});

test('the meeting sentences', () => {
  expect(MEETING_HINT).toBe("Works best with earphones: Scriber hears your microphone and the other apps' sound.");
  expect(MEETING_CONSENT).toBe('Recording others may require their consent. Let everyone in the meeting know you are recording.');
  expect(NO_NOTES_YET).toBe('This meeting has no notes yet.');
});

test("why a meeting has no notes: its status while they are written or after they failed, else that it has none yet", () => {
  const working = { id: 'm', state: 'working' as const, text: 'Writing the meeting notes…' };
  const failed = { id: 'm', state: 'failed' as const, text: 'Could not write the notes: connection refused.' };
  expect(notesReason(null, 'm')).toBe(NO_NOTES_YET);
  expect(notesReason(working, 'm')).toBe('Writing the meeting notes…');
  expect(notesReason(failed, 'm')).toBe('Could not write the notes: connection refused.');
  expect(notesReason({ ...failed, id: 'other' }, 'm'), "another entry's status").toBe(NO_NOTES_YET);
  expect(notesReason({ id: 'm', state: 'done', text: 'Notes written.' }, 'm')).toBe(NO_NOTES_YET);
});

test('notes runs split at **bold** pairs, an unpaired ** staying as text', () => {
  expect(notesRuns('plain')).toEqual([{ text: 'plain', bold: false }]);
  expect(notesRuns('a **b** c')).toEqual([
    { text: 'a ', bold: false },
    { text: 'b', bold: true },
    { text: ' c', bold: false },
  ]);
  expect(notesRuns('**all**')).toEqual([{ text: 'all', bold: true }]);
  expect(notesRuns('**one** and **two**')).toEqual([
    { text: 'one', bold: true },
    { text: ' and ', bold: false },
    { text: 'two', bold: true },
  ]);
  expect(notesRuns('2 ** 3 is **8')).toEqual([
    { text: '2 ', bold: false },
    { text: ' 3 is ', bold: true },
    { text: '8', bold: false },
  ]);
  expect(notesRuns('a ** b')).toEqual([{ text: 'a ** b', bold: false }]);
  expect(notesRuns('****')).toEqual([{ text: '****', bold: false }]);
  expect(notesRuns('')).toEqual([]);
});

test('notes become headings, lists and paragraphs', () => {
  const md = '## Summary\nWe met.\nIt went **well**.\n\n## Decisions\n- Ship it.\n* Keep **both**.\n+ Third.\n\n## Open questions\n- None.\n';
  expect(notesBlocks(md)).toEqual([
    { kind: 'heading', level: 4, runs: [{ text: 'Summary', bold: false }] },
    {
      kind: 'paragraph',
      runs: [
        { text: 'We met.', bold: false },
        { text: ' It went ', bold: false },
        { text: 'well', bold: true },
        { text: '.', bold: false },
      ],
    },
    { kind: 'heading', level: 4, runs: [{ text: 'Decisions', bold: false }] },
    {
      kind: 'list',
      items: [
        [{ text: 'Ship it.', bold: false }],
        [
          { text: 'Keep ', bold: false },
          { text: 'both', bold: true },
          { text: '.', bold: false },
        ],
        [{ text: 'Third.', bold: false }],
      ],
    },
    { kind: 'heading', level: 4, runs: [{ text: 'Open questions', bold: false }] },
    { kind: 'list', items: [[{ text: 'None.', bold: false }]] },
  ]);
});

test('heading levels sit under the pane: # and ## are h4, ### h5, deeper h6; closing #s go', () => {
  const levels = notesBlocks('# One\n## Two\n### Three\n#### Four\n##### Five\n###### Six ##\n####### Seven').map((b) =>
    b.kind === 'heading' ? [b.level, b.runs.map((r) => r.text).join('')] : [b.kind],
  );
  expect(levels).toEqual([
    [4, 'One'],
    [4, 'Two'],
    [5, 'Three'],
    [6, 'Four'],
    [6, 'Five'],
    [6, 'Six'],
    ['paragraph'],
  ]);
  expect(notesBlocks('#hashtag'), 'no space: not a heading').toEqual([{ kind: 'paragraph', runs: [{ text: '#hashtag', bold: false }] }]);
  expect(notesBlocks('## C# notes'), 'a # inside stays').toEqual([{ kind: 'heading', level: 4, runs: [{ text: 'C# notes', bold: false }] }]);
});

test('a blank line ends a list or a paragraph; a heading ends either; Windows line endings read the same', () => {
  expect(notesBlocks('- a\n\n- b').map((b) => b.kind)).toEqual(['list', 'list']);
  expect(notesBlocks('one\n\ntwo').map((b) => b.kind)).toEqual(['paragraph', 'paragraph']);
  expect(notesBlocks('- a\nafter').map((b) => b.kind), 'a line after a list starts a paragraph').toEqual(['list', 'paragraph']);
  expect(notesBlocks('para\n- a').map((b) => b.kind)).toEqual(['paragraph', 'list']);
  expect(notesBlocks('- a\n## H\n- b').map((b) => b.kind)).toEqual(['list', 'heading', 'list']);
  expect(notesBlocks('text\n## H\nmore').map((b) => b.kind)).toEqual(['paragraph', 'heading', 'paragraph']);
  expect(notesBlocks('## A\r\n- b\r\n\r\nc\rd')).toEqual(notesBlocks('## A\n- b\n\nc\nd'));
  expect(notesBlocks('  - indented')).toEqual([{ kind: 'list', items: [[{ text: 'indented', bold: false }]] }]);
  expect(notesBlocks('-not a bullet')).toEqual([{ kind: 'paragraph', runs: [{ text: '-not a bullet', bold: false }] }]);
  expect(notesBlocks('')).toEqual([]);
  expect(notesBlocks('\n  \n\t\n')).toEqual([]);
});

test('notes never carry markup: an injection attempt is plain text in the blocks', () => {
  const attack = '<img src=x onerror=alert(1)>';
  const md = `## Summary <script>alert(1)</script>\n${attack}\n- **<b onclick=alert(1)>x</b>**\n- [link](javascript:alert(1)) &amp; &lt;`;
  const blocks = notesBlocks(md);
  expect(blocks).toEqual([
    { kind: 'heading', level: 4, runs: [{ text: 'Summary <script>alert(1)</script>', bold: false }] },
    { kind: 'paragraph', runs: [{ text: attack, bold: false }] },
    {
      kind: 'list',
      items: [[{ text: '<b onclick=alert(1)>x</b>', bold: true }], [{ text: '[link](javascript:alert(1)) &amp; &lt;', bold: false }]],
    },
  ]);
  // Every block is text runs and nothing else: no field holds HTML for the view to inject.
  for (const block of blocks) {
    const runs = block.kind === 'list' ? block.items.flat() : block.runs;
    for (const run of runs) expect(Object.keys(run).sort()).toEqual(['bold', 'text']);
  }
});

test('the status alert: action error, then failure, then model error', () => {
  const failed: Snapshot = { ...base, phase: 'failed', error: 'boom', modelError: 'no model' };
  expect(statusAlert(failed, 'act')).toBe('act');
  expect(statusAlert(failed, null)).toBe('boom');
  expect(statusAlert({ ...failed, error: null }, null)).toBe('no model');
  expect(statusAlert({ ...failed, phase: 'ready' }, null)).toBe('no model');
  expect(statusAlert({ ...base, modelError: 'no model' }, 'act')).toBe('act');
  expect(statusAlert(base, null)).toBeNull();
  const others = "Others' voices are not being captured: there is no output device. Only your microphone is recording.";
  const meeting: Snapshot = { ...base, phase: 'recording', meeting: true, othersError: others, modelError: 'no model' };
  expect(statusAlert(meeting, null), "why the others are not heard, before the model's error").toBe(others);
  expect(statusAlert(meeting, 'act')).toBe('act');
  expect(statusAlert({ ...meeting, phase: 'failed', error: 'boom' }, null)).toBe('boom');
});

test('the default toggle shortcut is the core\'s Opt+Cmd+D', () => {
  expect(DEFAULT_TOGGLE_SHORTCUT).toBe('Opt+Cmd+D');
});

test('a toggle shortcut shows as Mac glyphs in the fixed order', () => {
  const cases: [string, string][] = [
    ['Opt+Cmd+D', '⌥⌘D'],
    ['Ctrl+Opt+Shift+Cmd+F13', '⌃⌥⇧⌘F13'],
    ['Opt+Cmd+Space', '⌥⌘Space'],
    ['Opt+Shift+Cmd+Tab', '⌥⇧⌘⇥'],
    ['Opt+Cmd+Return', '⌥⌘↩'],
    ['Opt+Cmd+Escape', '⌥⌘⎋'],
    ['nonsense', ''],
    ['Meta+D', ''],
  ];
  for (const [value, glyphs] of cases) {
    expect(shortcutGlyphs(value), value).toBe(glyphs);
  }
});

test('a toggle shortcut is named for assistive tech', () => {
  const cases: [string, string][] = [
    ['Opt+Cmd+D', 'Alt+Meta+D'],
    ['Ctrl+Opt+Shift+Cmd+F13', 'Control+Alt+Shift+Meta+F13'],
    ['Opt+Cmd+Space', 'Alt+Meta+Space'],
  ];
  for (const [value, aria] of cases) {
    expect(shortcutAria(value), value).toBe(aria);
  }
});

test('the toggle shortcut accept rule matches the core\'s accelerator', () => {
  for (const value of [
    'Opt+Cmd+D',
    'Opt+Cmd+K',
    'Ctrl+Opt+Shift+Cmd+F13',
    'Opt+Cmd+Space',
    'Opt+Shift+Cmd+Tab',
    'Opt+Cmd+Return',
    'Opt+F19',
    'Cmd+Escape',
  ]) {
    expect(isShortcut(value), value).toBe(true);
  }
  for (const value of [
    '',
    'D',
    'Cmd+Opt',
    'Cmd+Cmd+D',
    'Meta+D',
    'Opt+Cmd+X+',
    'Opt+Cmd+1',
    'Opt+Cmd+F20',
    'opt+cmd+d',
    'Opt+Cmd+KeyD',
    'Opt+Cmd+F0',
    'Shift+D',
    'Ctrl+D',
  ]) {
    expect(isShortcut(value), value).toBe(false);
  }
});

test('capturing a shortcut reads the key code, not the character', () => {
  const capture = (mods: Partial<KeyPress>, code: string) => captureShortcut({ ...press('', mods), code });
  expect(capture({ altKey: true }, 'KeyD')).toEqual({ kind: 'shortcut', value: 'Opt+D' });
  expect(capture({ altKey: true, metaKey: true }, 'KeyK')).toEqual({ kind: 'shortcut', value: 'Opt+Cmd+K' });
  expect(capture({ ctrlKey: true, altKey: true, shiftKey: true, metaKey: true }, 'F13')).toEqual({
    kind: 'shortcut',
    value: 'Ctrl+Opt+Shift+Cmd+F13',
  });
  expect(capture({ metaKey: true }, 'Enter')).toEqual({ kind: 'shortcut', value: 'Cmd+Return' });
  expect(capture({}, 'KeyD')).toEqual({ kind: 'needsModifier' });
  expect(capture({ altKey: true, metaKey: true }, 'Digit1')).toEqual({ kind: 'badKey' });
  expect(capture({ altKey: true, metaKey: true }, 'Escape')).toEqual({ kind: 'cancel' });
  expect(capture({}, '')).toEqual({ kind: 'badKey' });
  expect(capture({ altKey: true }, 'ArrowLeft')).toEqual({ kind: 'badKey' });
});

test('⌘⌫ asks to move the shown entry to the Trash, and only ⌘⌫ alone', () => {
  expect(deletesEntry(press('Backspace', { metaKey: true }))).toBe(true);
  expect(deletesEntry(press('Backspace'))).toBe(false);
  expect(deletesEntry(press('Delete', { metaKey: true }))).toBe(false);
  for (const mod of ['ctrlKey', 'altKey', 'shiftKey'] as const) {
    expect(deletesEntry(press('Backspace', { metaKey: true, [mod]: true })), mod).toBe(false);
  }
  expect(DELETE_SHORTCUT).toEqual({ aria: 'Meta+Backspace', hint: '⌘⌫' });
  expect(DELETE_TITLE).toBe(`Move to Trash (${DELETE_SHORTCUT.hint})`);
});

test('an entry exports as the core writes it: name heading, blank line, transcript, one newline', () => {
  expect(entryMarkdown('Board notes', 'First.\n\nSecond. \n\n')).toBe('# Board notes\n\nFirst.\n\nSecond.\n');
  expect(entryMarkdown('x', 'kept\u00a0\u3000')).toBe('# x\n\nkept\n');
  expect(entryMarkdown('x', 'zero width\uFEFF')).toBe('# x\n\nzero width\uFEFF\n');
  expect(entryMarkdown('x', '')).toBe('# x\n\n\n');
});

test('Export suggests a file name from the entry name', () => {
  expect(exportFileName('Board notes')).toBe('Board notes.md');
  expect(exportFileName(' a/b: c ')).toBe('a-b- c.md');
  expect(exportFileName('   ')).toBe('Recording.md');
  expect(exportFileName('A dictated note.')).toBe('A dictated note.md');
  expect(exportFileName(' ... ')).toBe('Recording.md');
  expect(exportFileName('é'.repeat(120))).toBe(`${'é'.repeat(100)}.md`);
  expect(exportFileName(`${'a'.repeat(99)} b`)).toBe(`${'a'.repeat(99)}.md`);
  expect(exportedNotice('/Users/me/Board notes.md')).toBe('Exported to Board notes.md.');
  expect(exportedNotice('Board notes.md')).toBe('Exported to Board notes.md.');
});

test('rename and export requests are the fixture shapes as JSON', () => {
  const shapes = JSON.parse(readFileSync(resolve(process.cwd(), '../../crates/scriber-core/tests/fixtures/bridge-shapes.json'), 'utf8')) as Record<string, Record<string, unknown>>;
  expect(JSON.parse(renameRequest('20261026-140309', 'Board notes'))).toEqual(shapes.entryRename);
  expect(JSON.parse(exportRequest('20261026-140309', '/Users/me/Documents/Board notes.md'))).toEqual(shapes.entryExport);
});
