import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';

import { expect, test } from '@playwright/test';

import { editKey, editRequest, SESSION_CHANGES } from '../../src/lib/format';
import {
  badRequest,
  CLEANED_AGAIN,
  cleanFailed,
  CLEANING_AGAIN,
  CLEANUP_UNCHANGED,
  cleanupNotUsed,
  diff,
  dictating,
  DOWNLOADING,
  ENTRY_BUSY,
  HEARD_AGAIN,
  MAX_CELLS,
  Mock,
  NO_AUDIO,
  NO_EDIT,
  NO_RAW,
  NOT_IN_LIBRARY,
  preloaded,
  rawOf,
  REDO_CLEANUP_FAILED,
  REDO_FAILED,
  SAVED,
  TRANSCRIBED_AGAIN,
  transcribeFailed,
  TRANSCRIBING_AGAIN,
  withLearned,
} from '../../src/lib/mock';
import type { Change, Snapshot } from '../../src/lib/types';

// The mock's editing, redoing and changes, held to the core
// (crates/scriber-core/src/dictation/redo.rs and diff.rs, and their tests in
// crates/scriber-core/tests/library_redo.rs and diff.rs).

const FIXTURE = resolve(process.cwd(), '../../crates/scriber-core/tests/fixtures/bridge-shapes.json');
const shapes = JSON.parse(readFileSync(FIXTURE, 'utf8')) as Record<string, Snapshot>;

const same = (text: string): Change => ({ kind: 'same', text });
const ins = (text: string): Change => ({ kind: 'inserted', text });
const del = (text: string): Change => ({ kind: 'deleted', text });

/** Lets the mock's background jobs run. */
async function settled(): Promise<void> {
  for (let i = 0; i < 10; i++) await Promise.resolve();
}

const A = preloaded(0).id;
const B = preloaded(1).id;

async function transcriptOf(mock: Mock, id: string): Promise<string> {
  return mock.libraryGet(id);
}

test('the sentences are the core sentences', () => {
  expect([SAVED, NO_EDIT, TRANSCRIBING_AGAIN, CLEANING_AGAIN, TRANSCRIBED_AGAIN, CLEANED_AGAIN, CLEANUP_UNCHANGED]).toEqual([
    'Saved.',
    'No changes to save.',
    'Transcribing this recording again…',
    'Cleaning up this recording with local AI…',
    'Transcribed again.',
    'Cleaned up again.',
    'Cleanup changed nothing.',
  ]);
  expect(ENTRY_BUSY).toBe('A recording is already being redone. Try again once it is finished.');
  expect(NO_AUDIO).toBe('This recording keeps no audio to transcribe.');
  expect(NO_RAW).toBe('There is no text from before cleanup to compare with.');
  expect(dictating('transcribeEntry')).toBe('Finish or discard the dictation first, then transcribe the recording again.');
  expect(dictating('cleanEntry')).toBe('Finish or discard the dictation first, then clean up the recording again.');
  expect(transcribeFailed('x')).toBe('Could not transcribe this recording again: x.');
  expect(cleanFailed('x')).toBe('Could not clean up this recording again: x.');
  expect(cleanupNotUsed('x')).toBe("Transcribed again, without the local AI's cleanup: x.");
  expect(withLearned('Saved.', ['A', 'B'])).toBe('Saved. Learned: A, B.');
  expect(withLearned('Saved.', [])).toBe('Saved.');
  expect(badRequest('editEntry')).toBe('That request to edit the recording is not valid.');
  expect(editRequest('20261026-140309', 'a\nb')).toBe('{"id":"20261026-140309","text":"a\\nb"}');
  expect(SESSION_CHANGES).toBe('session');
});

test("the diff is the core's, case for case", () => {
  expect(MAX_CELLS).toBe(4_000_000);
  const fixture = shapes.snapshot;
  expect(diff(fixture?.rawText ?? '', fixture?.text ?? ''), 'the fixture').toEqual(fixture?.changes?.parts);
  const cases: [string, string, Change[]][] = [
    ['one two\n\nthree', 'one two\n\nthree', [same('one two\n\nthree')]],
    ['', '', []],
    ['  \n ', ' ', []],
    ['the tight beam board', 'the tightbeam board', [same('the '), del('tight beam '), ins('tightbeam '), same('board')]],
    ['check the board', 'check the whole board', [same('check the '), ins('whole '), same('board')]],
    ['um check the board', 'check the board', [del('um '), same('check the board')]],
    ['check the board', 'check the board now', [same('check the board '), ins('now')]],
    ['', 'all new', [ins('all new')]],
    ['all gone', '', [del('all gone')]],
    ['a b', 'a', [same('a'), del(' b')]],
    ['a b c', 'a x', [same('a '), del('b c '), ins('x')]],
    ['one   two', 'one two', [same('one two')]],
    ['  lead in', 'lead in', [same('lead in')]],
    ['keep gone\n\nend', 'keep end', [same('keep '), del('gone\n\n'), same('end')]],
    ['Hello world', 'hello world', [del('Hello '), ins('hello '), same('world')]],
    ['board.', 'board', [del('board. '), ins('board')]],
    ['a x a', 'a y a', [same('a '), del('x '), ins('y '), same('a')]],
    ['x a b', 'a b x', [del('x '), same('a b '), ins('x')]],
    ['a b', 'b a', [del('a '), same('b '), ins('a')]],
  ];
  for (const [from, to, want] of cases) expect(diff(from, to), JSON.stringify([from, to])).toEqual(want);
  const scattered = diff(
    'so I think we should check the board and then once it is done let me know',
    'So I think we should check the Talos board, and once it is done, let me know.',
  );
  expect(scattered).toEqual([
    del('so '),
    ins('So '),
    same('I think we should check the '),
    del('board '),
    ins('Talos board, '),
    same('and '),
    del('then '),
    same('once it is '),
    del('done '),
    ins('done, '),
    same('let me '),
    del('know '),
    ins('know.'),
  ]);
  const framed = (first: string, n: number, last: string): string => `${first} ${Array.from({ length: n - 2 }, (_, i) => `w${String(i + 1)} `).join('')}${last} `;
  expect(diff(framed('x0', 2000, 'y0'), framed('x1', 2000, 'y1')).map((c) => c.kind), 'at the limit').toEqual(['deleted', 'inserted', 'same', 'deleted', 'inserted']);
  const [from, to] = [framed('x0', 2001, 'y0'), framed('x1', 2001, 'y1')];
  expect(diff(from, to), 'past it').toEqual([del(from), ins(to)]);
});

test('an edit is saved keeping the text before it, learns like Copy, and bumps the library like the core', async () => {
  const mock = new Mock('?library=2');
  const before = await mock.state();
  const after = await mock.act('editEntry', editRequest(A, 'This is the tightbeam recording number 1.'));
  expect(after.entryStatus, 'saved').toEqual({ id: A, state: 'done', text: SAVED });
  expect(after.libraryRevision).toBe(before.libraryRevision + 1);
  expect(after.revision, 'the library and the action').toBe(before.revision + 2);
  const [first] = await mock.libraryList();
  expect(first?.raw, 'raw text kept').toBe(true);
  expect(first?.summary, 'a model summary stays').toBe('Preloaded recording number 1.');
  const learning = await mock.act('editEntry', editRequest(A, 'This is the Tightbeam recording number 1.'));
  expect(learning.entryStatus?.text, 'learned').toBe(withLearned(SAVED, ['Tightbeam']));
  expect(learning.learned, "not the session's").toEqual([]);
  const unchanged = await mock.act('editEntry', editRequest(A, 'This is the Tightbeam recording number 1.'));
  expect(unchanged.entryStatus?.text).toBe(NO_EDIT);
  expect(unchanged.libraryRevision, 'nothing to list').toBe(learning.libraryRevision);
  expect(unchanged.revision).toBe(learning.revision + 1);
  const shown = await mock.act('showChanges', A);
  expect(shown.changes, 'raw is the text before the first edit').toEqual({
    id: A,
    parts: diff(preloaded(0).transcript, 'This is the Tightbeam recording number 1.'),
  });
  for (const [text, sentence] of [
    ['not json', badRequest('editEntry')],
    [JSON.stringify({ id: A }), badRequest('editEntry')],
    [editRequest('../segments', 'x'), NOT_IN_LIBRARY],
  ] as const) {
    await expect(mock.act('editEntry', text), text).rejects.toThrow(sentence);
  }
});

test("an edit of an entry the session archived refreshes its excerpt; one a summary or a name holds keeps it", async () => {
  const mock = new Mock('?summaries=off');
  for (const step of ['new', 'record', 'done'] as const) await mock.act(step, '');
  await settled();
  const [entry] = await mock.libraryList();
  const id = entry?.id ?? '';
  await mock.act('editEntry', editRequest(id, 'A whole new text.'));
  expect((await mock.libraryList())[0]?.summary, 'the excerpt follows').toBe('A whole new text.');
  await mock.act('renameEntry', JSON.stringify({ id, name: 'Mine' }));
  await mock.act('editEntry', editRequest(id, 'Another text.'));
  expect((await mock.libraryList())[0]?.summary, 'the name stays').toBe('Mine');
});

test('a transcription redo runs in the background and replaces the transcript like the core', async () => {
  const mock = new Mock('?library=2');
  mock.handle.hold('transcribe');
  const events: Snapshot[] = [];
  mock.onChange((s) => events.push(s));
  const working = await mock.act('transcribeEntry', A);
  expect(working.entryStatus).toEqual({ id: A, state: 'working', text: TRANSCRIBING_AGAIN });
  await expect(mock.act('cleanEntry', B), 'one at a time').rejects.toThrow(ENTRY_BUSY);
  await expect(mock.act('editEntry', editRequest(A, 'x')), 'not while redone').rejects.toThrow(ENTRY_BUSY);
  await mock.act('editEntry', editRequest(B, 'Edited.'));
  mock.handle.release('transcribe');
  await settled();
  const done = mock.snapshot();
  expect(done.entryStatus).toEqual({ id: A, state: 'done', text: TRANSCRIBED_AGAIN });
  expect(await transcriptOf(mock, A)).toBe(HEARD_AGAIN);
  expect(done.libraryRevision, 'the redo relists').toBe(working.libraryRevision + 2);
  expect(events.at(-1), 'announced').toEqual(done);
  expect((await mock.libraryList()).every((e) => e.raw), 'both keep raw text').toBe(true);
});

test('with cleanup on a transcription redo goes on to a cleanup', async () => {
  const mock = new Mock('?library=1&cleanup=on');
  mock.handle.hold('cleanup');
  await mock.act('transcribeEntry', A);
  await settled();
  expect(mock.snapshot().entryStatus).toEqual({ id: A, state: 'working', text: CLEANING_AGAIN });
  mock.handle.release('cleanup');
  await settled();
  expect(mock.snapshot().entryStatus?.text).toBe(TRANSCRIBED_AGAIN);
  expect(await transcriptOf(mock, A)).toBe(HEARD_AGAIN);
});

test('a cleanup redo runs from the raw text, and one that changes nothing says so', async () => {
  const mock = new Mock('?library=1&raw=1');
  const listed = await mock.libraryList();
  expect(listed[0]?.raw).toBe(true);
  const working = await mock.act('cleanEntry', A);
  expect(working.entryStatus).toEqual({ id: A, state: 'working', text: CLEANING_AGAIN });
  await settled();
  expect(mock.snapshot().entryStatus?.text).toBe(CLEANED_AGAIN);
  expect(await transcriptOf(mock, A), "the mock cleaner answers Whisper's text").toBe(rawOf(preloaded(0).transcript));
  const before = mock.snapshot();
  await mock.act('cleanEntry', A);
  await settled();
  expect(mock.snapshot().entryStatus?.text).toBe(CLEANUP_UNCHANGED);
  expect(mock.snapshot().libraryRevision, 'nothing to list').toBe(before.libraryRevision);
});

test('failed redos change nothing and say why; a transcription keeps its text without cleanup', async () => {
  const mock = new Mock('?library=1&redo=fail');
  await mock.act('transcribeEntry', A);
  await settled();
  expect(mock.snapshot().entryStatus).toEqual({ id: A, state: 'failed', text: transcribeFailed(REDO_FAILED) });
  await mock.act('cleanEntry', A);
  await settled();
  expect(mock.snapshot().entryStatus).toEqual({ id: A, state: 'failed', text: cleanFailed(REDO_CLEANUP_FAILED) });
  expect(await transcriptOf(mock, A)).toBe(preloaded(0).transcript);
  expect((await mock.libraryList())[0]?.raw, 'no raw text written').toBe(false);
  const chained = new Mock('?library=1&cleanup=on&redo=fail');
  const redo = chained as unknown as { redoFails: boolean };
  redo.redoFails = false;
  chained.handle.hold('cleanup');
  await chained.act('transcribeEntry', A);
  await settled();
  redo.redoFails = true;
  chained.handle.release('cleanup');
  await settled();
  expect(chained.snapshot().entryStatus?.text).toBe(cleanupNotUsed(REDO_CLEANUP_FAILED));
  expect(await transcriptOf(chained, A)).toBe(HEARD_AGAIN);
});

test('redos are refused while dictating, without the model or audio, and a deleted entry is not written', async () => {
  const mock = new Mock('?library=2');
  await mock.act('new', '');
  await mock.act('record', '');
  for (const action of ['cleanEntry', 'transcribeEntry'] as const) await expect(mock.act(action, A), action).rejects.toThrow(dictating(action));
  await mock.act('discard', '');
  await expect(mock.act('transcribeEntry', '../x')).rejects.toThrow(NOT_IN_LIBRARY);
  await expect(new Mock('?library=1&audio=none').act('transcribeEntry', A)).rejects.toThrow(NO_AUDIO);
  await expect(new Mock('?library=1&model=download').act('transcribeEntry', A)).rejects.toThrow(DOWNLOADING);
  mock.handle.hold('transcribe');
  await mock.act('transcribeEntry', A);
  await mock.act('deleteEntry', A);
  mock.handle.release('transcribe');
  await settled();
  expect(mock.snapshot().entryStatus).toEqual({ id: A, state: 'failed', text: NOT_IN_LIBRARY });
  await mock.act('undoDelete', '');
  expect(await transcriptOf(mock, A), 'as it was').toBe(preloaded(0).transcript);
});

test('the changes follow the session and entries like the core', async () => {
  const mock = new Mock('?library=1&raw=1');
  for (const step of ['new', 'record', 'done'] as const) await mock.act(step, '');
  await settled();
  await expect(mock.act('showChanges', B), 'not listed').rejects.toThrow(NOT_IN_LIBRARY);
  const session = await mock.act('showChanges', SESSION_CHANGES);
  expect(session.changes).toEqual({ id: SESSION_CHANGES, parts: [same('This is part 1 of the dictation.')] });
  const copied = await mock.act('copy', 'This is part one of the dictation.');
  expect(copied.changes?.parts, 'a Copy shows').toEqual(diff('This is part 1 of the dictation.', 'This is part one of the dictation.'));
  const fresh = await mock.act('new', '');
  expect(fresh.changes, 'gone with the session').toBeNull();
  await expect(mock.act('showChanges', SESSION_CHANGES), 'not finished').rejects.toThrow(NO_RAW);
  const entry = await mock.act('showChanges', A);
  expect(entry.changes).toEqual({ id: A, parts: diff(rawOf(preloaded(0).transcript), preloaded(0).transcript) });
  expect((await mock.act('showChanges', '')).changes, 'hidden').toBeNull();
  await expect(new Mock('?library=1').act('showChanges', A), 'no raw text').rejects.toThrow(NO_RAW);
  await mock.act('showChanges', A);
  expect((await mock.act('deleteEntry', A)).changes, 'gone with the entry').toBeNull();
});

test('editKey: ⌘S and ⌘↩ save, Escape cancels, anything else is not an edit key', () => {
  const press = (key: string, mods: Partial<Record<'metaKey' | 'ctrlKey' | 'altKey' | 'shiftKey', boolean>> = {}) => ({
    key,
    code: '',
    metaKey: false,
    ctrlKey: false,
    altKey: false,
    shiftKey: false,
    ...mods,
  });
  expect(editKey(press('s', { metaKey: true }))).toBe('save');
  expect(editKey(press('S', { metaKey: true }))).toBe('save');
  expect(editKey(press('Enter', { metaKey: true }))).toBe('save');
  expect(editKey(press('Escape'))).toBe('cancel');
  for (const p of [
    press('s'),
    press('Enter'),
    press('s', { metaKey: true, shiftKey: true }),
    press('s', { metaKey: true, ctrlKey: true }),
    press('Enter', { metaKey: true, altKey: true }),
    press('Escape', { shiftKey: true }),
    press('Escape', { metaKey: true }),
    press('Escape', { ctrlKey: true }),
    press('Escape', { altKey: true }),
    press('a', { metaKey: true }),
  ]) {
    expect(editKey(p), JSON.stringify(p)).toBeNull();
  }
});
