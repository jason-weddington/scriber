import { expect, test } from '@playwright/test';

import { termAddRequest, termRemoveRequest } from '../../src/lib/format';
import { badRequest, Mock, SOME_LEARNED, SOME_VOCABULARY, TERM_SAVE_REASON } from '../../src/lib/mock';
import { TERM_COMMENT, termMissing, termSaveFailed, termTaken } from '../../src/lib/mock-terms';
import type { Action, Phase, Snapshot, VocabularyView } from '../../src/lib/types';

// The mock's vocabulary editor, held to the core
// (crates/scriber-core/src/dictation/vocab.rs and its tests in
// crates/scriber-core/tests/vocabulary_edit.rs, `mod session`).

async function settled(): Promise<void> {
  for (let i = 0; i < 5; i++) await Promise.resolve();
}

function view(s: Snapshot): VocabularyView {
  expect(s.vocabularyView).not.toBeNull();
  return s.vocabularyView as VocabularyView;
}

const SOME: VocabularyView = {
  vocabulary: [
    { term: 'Tauri', spoken: null },
    { term: 'SQL', spoken: 'sequel' },
    { term: 'Scriber', spoken: null },
  ],
  learned: SOME_LEARNED,
};

/** A finished mock session whose Copy learned `Dictation` over `SOME_LEARNED`. */
async function learnedSession(): Promise<Mock> {
  const mock = new Mock('?terms=some');
  for (const step of ['new', 'record', 'done'] as const) await mock.act(step, '');
  await settled();
  const copied = await mock.act('copy', mock.snapshot().text.replace('dictation', 'Dictation'));
  expect(copied.learned).toEqual(['Dictation']);
  return mock;
}

test('the view lists both files while open, in every phase, one revision each', async () => {
  const steps: [Phase, Action | null][] = [
    ['idle', null],
    ['ready', 'new'],
    ['recording', 'record'],
  ];
  const mock = new Mock('?terms=some');
  expect(mock.snapshot().vocabularyView, 'closed at launch').toBeNull();
  for (const [phase, step] of steps) {
    if (step !== null) await mock.act(step, '');
    const before = mock.snapshot().revision;
    const opened = await mock.act('openVocabulary', '');
    expect(opened.revision, phase).toBe(before + 1);
    expect(opened.vocabularyView, phase).toEqual(SOME);
    const closed = await mock.act('closeVocabulary', '');
    expect([closed.vocabularyView, closed.phase, closed.revision], phase).toEqual([null, phase, before + 2]);
  }
  const many = view(await new Mock('?terms=many').act('openVocabulary', ''));
  expect([many.vocabulary.length, many.vocabulary[0]?.term, many.learned.length, many.learned[39]]).toEqual([40, 'Term 01', 40, 'learned40']);
  expect(view(await new Mock('').act('openVocabulary', '')), 'none by default').toEqual({ vocabulary: [], learned: [] });
});

test('adding and removing glossary terms answers like the core', async () => {
  const mock = new Mock('?terms=some');
  await mock.act('openVocabulary', '');
  const added = await mock.act('addTerm', termAddRequest('vocabulary', ' Zed ', 'zedd'));
  expect(view(added).vocabulary.at(-1)).toEqual({ term: 'Zed', spoken: 'zedd' });
  const before = mock.snapshot();
  for (const [text, error] of [
    [termAddRequest('vocabulary', 'tauri', ''), termTaken('vocabulary')],
    [termAddRequest('vocabulary', '#x', ''), TERM_COMMENT],
    ['{}', badRequest('addTerm')],
    ['not json', badRequest('addTerm')],
    ['[]', badRequest('addTerm')],
    [JSON.stringify({ list: 'glossary', term: 'x', spoken: '' }), badRequest('addTerm')],
    [JSON.stringify({ list: 'vocabulary', term: 1, spoken: '' }), badRequest('addTerm')],
    [termAddRequest('learned', 'Kit', 'kit it'), badRequest('addTerm')],
  ] as const) {
    await expect(mock.act('addTerm', text), text).rejects.toThrow(error);
  }
  expect(mock.snapshot(), 'refusals change nothing').toEqual(before);
  const removed = await mock.act('removeTerm', termRemoveRequest('vocabulary', 'SQL'));
  expect(view(removed).vocabulary.map((t) => t.term)).toEqual(['Tauri', 'Scriber', 'Zed']);
  expect(removed.revision).toBe(before.revision + 1);
  await expect(mock.act('removeTerm', termRemoveRequest('vocabulary', 'SQL'))).rejects.toThrow(termMissing('vocabulary'));
  await expect(mock.act('removeTerm', termAddRequest('vocabulary', 'Tauri', ''))).rejects.toThrow(badRequest('removeTerm'));
});

test('learned terms are added first, removed and promoted, and Undo never writes a removed one back', async () => {
  const mock = await learnedSession();
  const added = await mock.act('addTerm', termAddRequest('learned', 'Kit', ''));
  expect(view(await mock.act('openVocabulary', '')).learned).toEqual(['Kit', 'Dictation', ...SOME_LEARNED]);
  expect(added.learned, "the Copy's terms are unchanged").toEqual(['Dictation']);
  await expect(mock.act('addTerm', termAddRequest('learned', 'kit', ''))).rejects.toThrow(termTaken('learned'));
  await expect(mock.act('addTerm', termAddRequest('learned', 'Tauri', ''))).rejects.toThrow(termTaken('vocabulary'));
  const removed = await mock.act('removeTerm', termRemoveRequest('learned', 'tightbeam'));
  expect(view(removed).learned).toEqual(['Kit', 'Dictation', 'Vortac']);
  const promoted = await mock.act('promoteTerm', 'Dictation');
  expect(promoted.learned, 'forgotten').toEqual([]);
  expect(view(promoted).vocabulary.at(-1)).toEqual({ term: 'Dictation', spoken: null });
  expect(view(promoted).learned).toEqual(['Kit', 'Vortac']);
  await expect(mock.act('promoteTerm', 'Dictation')).rejects.toThrow(termMissing('learned'));
  await expect(mock.act('promoteTerm', 'Kit')).resolves.toBeTruthy();
  const undone = await mock.act('undoLearn', '');
  expect(view(undone).learned, 'Undo restores the list before the Copy, less what was removed, plus what was added').toEqual(['Vortac']);
  await expect(mock.act('removeTerm', termRemoveRequest('learned', 'tightbeam'))).rejects.toThrow(termMissing('learned'));
});

test("Undo learning after the editor's edits restores the list with those edits", async () => {
  const mock = await learnedSession();
  await mock.act('removeTerm', termRemoveRequest('learned', 'Dictation'));
  await mock.act('addTerm', termAddRequest('learned', 'Vortac2', ''));
  await mock.act('removeTerm', termRemoveRequest('learned', 'Vortac'));
  const undone = await mock.act('undoLearn', '');
  expect(undone.learned).toEqual([]);
  expect(view(await mock.act('openVocabulary', '')).learned).toEqual(['Vortac2', 'tightbeam']);
});

test('a promoted term that is in the glossary is refused, and learning skips glossary lines', async () => {
  const mock = new Mock('?terms=some');
  await mock.act('addTerm', termAddRequest('learned', 'Kit', ''));
  await mock.act('addTerm', termAddRequest('vocabulary', 'kit', ''));
  await expect(mock.act('promoteTerm', 'Kit')).rejects.toThrow(termTaken('vocabulary'));
  for (const step of ['new', 'record', 'done'] as const) await mock.act(step, '');
  await settled();
  await mock.act('addTerm', termAddRequest('vocabulary', 'Dictation', ''));
  const copied = await mock.act('copy', mock.snapshot().text.replace('dictation', 'Dictation'));
  expect(copied.learned, 'spelled exactly as a glossary line').toEqual([]);
});

test('a write that fails says so and changes nothing', async () => {
  const mock = new Mock('?terms=some&termSave=fail');
  await mock.act('openVocabulary', '');
  const before = mock.snapshot();
  for (const [action, text, list] of [
    ['addTerm', termAddRequest('vocabulary', 'Zed', ''), 'vocabulary'],
    ['addTerm', termAddRequest('learned', 'Zed', ''), 'learned'],
    ['removeTerm', termRemoveRequest('vocabulary', 'Tauri'), 'vocabulary'],
    ['removeTerm', termRemoveRequest('learned', 'tightbeam'), 'learned'],
    ['promoteTerm', 'tightbeam', 'vocabulary'],
  ] as const) {
    await expect(mock.act(action, text), `${action} ${text}`).rejects.toThrow(termSaveFailed(list, TERM_SAVE_REASON));
  }
  expect(mock.snapshot()).toEqual(before);
  expect(SOME_VOCABULARY).toContain('# Project names\n\n');
});
