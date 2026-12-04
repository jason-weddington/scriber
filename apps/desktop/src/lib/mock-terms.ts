// The mock's port of the core's vocabulary editor rules
// (crates/scriber-core/src/vocabulary_edit.rs) and its glossary reader
// (crates/scriber-core/src/vocabulary.rs `terms`), over in-memory text.
// tests/unit/mock-terms.spec.ts holds it to the core's cases.

import type { TermList, VocabularyTerm } from './types';

/** The longest term or spoken form, in characters (the core's vocabulary_edit::MAX_CHARS). */
export const MAX_TERM_CHARS = 64;

/** What stands between a glossary term and its spoken form. */
const SPOKEN = ' (spoken: ';

/** How the core names each list in its sentences (`impl Display for TermList`). */
export const LIST_NAMES: Readonly<Record<TermList, string>> = {
  vocabulary: 'vocabulary',
  learned: 'learned vocabulary',
};

/** The core's TermError sentences. */
export const TERM_EMPTY = 'A term needs some text.';
export const TERM_TOO_LONG = `A term is at most ${MAX_TERM_CHARS} characters.`;
export const TERM_COMMENT = 'A term cannot start with #, which marks a comment.';
export const SPOKEN_IN_TERM = 'Put how the term is said in the spoken form.';
export const SPOKEN_TOO_LONG = `A spoken form is at most ${MAX_TERM_CHARS} characters.`;
export const SPOKEN_PARENTHESES = 'A spoken form cannot contain parentheses.';

/** The core's TermError::Taken. */
export function termTaken(list: TermList): string {
  return `That term is already in the ${LIST_NAMES[list]}.`;
}

/** The core's TermError::Missing. */
export function termMissing(list: TermList): string {
  return `That term is no longer in the ${LIST_NAMES[list]}.`;
}

/** The core's DictationError::TermSave. */
export function termSaveFailed(list: TermList, reason: string): string {
  return `Could not save the ${LIST_NAMES[list]}: ${reason}`;
}

/** Whether `c` is a Unicode control character (Rust's char::is_control: general category Cc). */
function isControl(c: string): boolean {
  return /\p{Cc}/u.test(c);
}

/** Rust's str::trim: Unicode White_Space at both ends. */
function trim(text: string): string {
  return text.replace(/^[\s\u0085]+|[\s\u0085]+$/gu, '');
}

/** The core's vocabulary::terms: one term per line, trimmed, `#` lines skipped, control characters removed, empty ones skipped. */
export function glossaryTerms(file: string): string[] {
  const lines = file.split('\n');
  if (lines.at(-1) === '') lines.pop();
  return lines
    .map((line) => trim(line.endsWith('\r') ? line.slice(0, -1) : line))
    .filter((line) => !line.startsWith('#'))
    .map((line) => Array.from(line).filter((c) => !isControl(c)).join(''))
    .filter((term) => term !== '');
}

/** The core's clean: control characters removed, then trimmed. */
function clean(text: string): string {
  return trim(Array.from(text).filter((c) => !isControl(c)).join(''));
}

/** The core's vocabulary_edit::entry: a glossary term split into its written and spoken forms. */
export function termEntry(term: string): VocabularyTerm {
  if (term.endsWith(')')) {
    const body = term.slice(0, -1);
    const at = body.lastIndexOf(SPOKEN);
    if (at >= 0) {
      const written = trim(body.slice(0, at));
      const words = trim(body.slice(at + SPOKEN.length));
      if (written !== '' && words !== '') return { term: written, spoken: words };
    }
  }
  return { term, spoken: null };
}

/** The core's vocabulary_edit::entries. */
export function glossaryEntries(file: string): VocabularyTerm[] {
  return glossaryTerms(file).map(termEntry);
}

/** The core's vocabulary_edit::line. */
export function termLine(entry: VocabularyTerm): string {
  return entry.spoken === null ? entry.term : `${entry.term}${SPOKEN}${entry.spoken})`;
}

/** The core's vocabulary_edit::check: the typed term and spoken form ('' for none), cleaned and checked; throws the core's sentence. */
export function checkTerm(typed: string, spokenTyped: string): VocabularyTerm {
  const term = clean(typed);
  if (term === '') throw new Error(TERM_EMPTY);
  if (Array.from(term).length > MAX_TERM_CHARS) throw new Error(TERM_TOO_LONG);
  if (term.startsWith('#')) throw new Error(TERM_COMMENT);
  if (termEntry(term).spoken !== null) throw new Error(SPOKEN_IN_TERM);
  const words = clean(spokenTyped);
  if (words === '' || words.toLowerCase() === term.toLowerCase()) return { term, spoken: null };
  if (Array.from(words).length > MAX_TERM_CHARS) throw new Error(SPOKEN_TOO_LONG);
  if (/[()]/.test(words)) throw new Error(SPOKEN_PARENTHESES);
  return { term, spoken: words };
}

/** The core's vocabulary_edit::add: the line appended, every other byte kept. */
export function addLine(file: string, entry: VocabularyTerm): string {
  const lowered = entry.term.toLowerCase();
  if (glossaryEntries(file).some((e) => e.term.toLowerCase() === lowered)) throw new Error(termTaken('vocabulary'));
  const head = file === '' || file.endsWith('\n') ? file : `${file}\n`;
  return `${head}${termLine(entry)}\n`;
}

/** The core's vocabulary_edit::remove: the first line whose term is exactly `term` dropped, its line ending with it. */
export function removeLine(file: string, term: string): string {
  const pieces = file.match(/[^\n]*\n|[^\n]+$/g) ?? [];
  const at = pieces.findIndex((raw) => glossaryTerms(raw).map((t) => termEntry(t).term)[0] === term);
  if (at < 0) throw new Error(termMissing('vocabulary'));
  return pieces.filter((_, i) => i !== at).join('');
}

/** The core's vocabulary_edit::add_learned: at the head, the newest `max` kept. */
export function addLearned(list: readonly string[], term: string, vocabulary: readonly VocabularyTerm[], max: number): string[] {
  const lowered = term.toLowerCase();
  if (list.some((t) => t.toLowerCase() === lowered)) throw new Error(termTaken('learned'));
  if (vocabulary.some((e) => e.term === term)) throw new Error(termTaken('vocabulary'));
  return [term, ...list].slice(0, max);
}

/** The core's vocabulary_edit::remove_learned. */
export function removeLearned(list: readonly string[], term: string): string[] {
  if (!list.includes(term)) throw new Error(termMissing('learned'));
  return list.filter((t) => t !== term);
}
