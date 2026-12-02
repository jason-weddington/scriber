import { expect, test } from '@playwright/test';

import {
  addLearned,
  addLine,
  checkTerm,
  glossaryEntries,
  glossaryTerms,
  MAX_TERM_CHARS,
  removeLearned,
  removeLine,
  SPOKEN_IN_TERM,
  SPOKEN_PARENTHESES,
  SPOKEN_TOO_LONG,
  TERM_COMMENT,
  TERM_EMPTY,
  TERM_TOO_LONG,
  termEntry,
  termLine,
  termMissing,
  termSaveFailed,
  termTaken,
} from '../../src/lib/mock-terms';
import type { VocabularyTerm } from '../../src/lib/types';

// The mock's port of the vocabulary editor's rules, held to the core's cases
// (crates/scriber-core/tests/vocabulary_edit.rs, `mod rules`).

function plain(term: string): VocabularyTerm {
  return { term, spoken: null };
}

function said(term: string, spoken: string): VocabularyTerm {
  return { term, spoken };
}

test('the glossary is read like the core reads it', () => {
  expect(glossaryTerms('# Names\n\n  Tauri \nSQL (spoken: sequel)\r\n#x\n\u0007 \u0007Zed\nlast')).toEqual(['Tauri', 'SQL (spoken: sequel)', ' Zed', 'last']);
  expect(glossaryTerms('')).toEqual([]);
  expect(glossaryTerms('\u0085a\u0085\n')).toEqual(['a']);
});

test('a line splits into its term and spoken form', () => {
  expect(termEntry('SQL (spoken: sequel)')).toEqual(said('SQL', 'sequel'));
  expect(termEntry('tight-beam (spoken:  tight beam )')).toEqual(said('tight-beam', 'tight beam'));
  expect(termEntry('a (spoken: b) (spoken: c)'), 'the last form wins').toEqual(said('a (spoken: b)', 'c'));
  for (const whole of ['Tauri', 'x (spoken: y', 'x (spoken: )', ' (spoken: x)', '(spoken: x)', 'x(spoken: y)', 'x (said: y)']) {
    expect(termEntry(whole), whole).toEqual(plain(whole));
  }
  expect(termLine(said('SQL', 'sequel'))).toBe('SQL (spoken: sequel)');
  expect(termLine(plain('Tauri'))).toBe('Tauri');
  expect(glossaryEntries('# Names\n\n  Tauri \nSQL (spoken: sequel)\r\n#x (spoken: y)\n')).toEqual([plain('Tauri'), said('SQL', 'sequel')]);
});

test('a term is checked by the glossary rules', () => {
  expect(MAX_TERM_CHARS).toBe(64);
  expect(checkTerm(' Ta\u0007uri\t', ''), 'cleaned').toEqual(plain('Tauri'));
  expect(checkTerm('\u0007 x', ''), 'control, then trim').toEqual(plain('x'));
  for (const empty of ['', '  ', '\u0007\t']) expect(() => checkTerm(empty, '')).toThrow(TERM_EMPTY);
  expect(checkTerm('é'.repeat(64), '')).toEqual(plain('é'.repeat(64)));
  expect(() => checkTerm('é'.repeat(65), '')).toThrow(TERM_TOO_LONG);
  expect(() => checkTerm(' #x', '')).toThrow(TERM_COMMENT);
  expect(checkTerm('a#', '')).toEqual(plain('a#'));
  expect(() => checkTerm('SQL (spoken: sequel)', '')).toThrow(SPOKEN_IN_TERM);
  expect(checkTerm('C (x)', '')).toEqual(plain('C (x)'));
  expect(checkTerm('SQL', ' seq\u0007uel ')).toEqual(said('SQL', 'sequel'));
  for (const none of ['', '  ', 'sql', ' SQL ']) expect(checkTerm('SQL', none), none).toEqual(plain('SQL'));
  expect(checkTerm('SQL', 'é'.repeat(64))).toEqual(said('SQL', 'é'.repeat(64)));
  expect(() => checkTerm('SQL', 'é'.repeat(65))).toThrow(SPOKEN_TOO_LONG);
  for (const parens of ['(seq', 'seq)', 'se (q) l']) expect(() => checkTerm('SQL', parens), parens).toThrow(SPOKEN_PARENTHESES);
});

test('the sentences are the core sentences', () => {
  expect([TERM_EMPTY, TERM_TOO_LONG, TERM_COMMENT, SPOKEN_IN_TERM, SPOKEN_TOO_LONG, SPOKEN_PARENTHESES]).toEqual([
    'A term needs some text.',
    'A term is at most 64 characters.',
    'A term cannot start with #, which marks a comment.',
    'Put how the term is said in the spoken form.',
    'A spoken form is at most 64 characters.',
    'A spoken form cannot contain parentheses.',
  ]);
  expect(termTaken('vocabulary')).toBe('That term is already in the vocabulary.');
  expect(termTaken('learned')).toBe('That term is already in the learned vocabulary.');
  expect(termMissing('vocabulary')).toBe('That term is no longer in the vocabulary.');
  expect(termMissing('learned')).toBe('That term is no longer in the learned vocabulary.');
  expect(termSaveFailed('learned', 'disk full')).toBe('Could not save the learned vocabulary: disk full');
});

const HAND = '# My terms\r\n\n  Tauri  \n# Tauri\nSQL (spoken: sequel)\r\n\nlast';

test('adding keeps every other byte', () => {
  expect(addLine(HAND, plain('Zed'))).toBe(`${HAND}\nZed\n`);
  expect(addLine('a\n', said('SQL', 'sequel'))).toBe('a\nSQL (spoken: sequel)\n');
  expect(addLine('', plain('Zed'))).toBe('Zed\n');
  for (const taken of ['tauri', 'sql', 'LAST']) expect(() => addLine(HAND, plain(taken)), taken).toThrow(termTaken('vocabulary'));
  expect(addLine('# Zed\n', plain('Zed')), 'a comment is not a term').toBe('# Zed\nZed\n');
});

test('removing drops only the first line with the term', () => {
  expect(removeLine(HAND, 'Tauri')).toBe('# My terms\r\n\n# Tauri\nSQL (spoken: sequel)\r\n\nlast');
  expect(removeLine(HAND, 'SQL')).toBe('# My terms\r\n\n  Tauri  \n# Tauri\n\nlast');
  expect(removeLine(HAND, 'last')).toBe('# My terms\r\n\n  Tauri  \n# Tauri\nSQL (spoken: sequel)\r\n\n');
  expect(removeLine('a\nb\na\n', 'a'), 'first only').toBe('b\na\n');
  for (const missing of ['tauri', '# Tauri', 'My terms', 'SQL (spoken: sequel)', '']) {
    expect(() => removeLine(HAND, missing), missing).toThrow(termMissing('vocabulary'));
  }
  expect(() => removeLine('', 'a')).toThrow(termMissing('vocabulary'));
});

test('the learned list takes new terms at its head', () => {
  const list = ['tightbeam', 'Scriber'];
  expect(addLearned(list, 'Zed', [], 100)).toEqual(['Zed', 'tightbeam', 'Scriber']);
  expect(() => addLearned(list, 'SCRIBER', [], 100)).toThrow(termTaken('learned'));
  expect(() => addLearned(list, 'Zed', [said('Zed', 'zed')], 100)).toThrow(termTaken('vocabulary'));
  expect(addLearned(list, 'Zed', [plain('zed')], 100)).toEqual(['Zed', 'tightbeam', 'Scriber']);
  const full = Array.from({ length: 100 }, (_, i) => `t${String(i)}`);
  const added = addLearned(full, 'new', [], 100);
  expect([added.length, added[0], added.at(-1)]).toEqual([100, 'new', 't98']);
  expect(removeLearned(list, 'Scriber')).toEqual(['tightbeam']);
  expect(() => removeLearned(list, 'scriber')).toThrow(termMissing('learned'));
});
