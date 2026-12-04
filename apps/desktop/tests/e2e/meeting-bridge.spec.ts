import { expect, test } from './fixtures';

import { open } from './helpers';
import {
  AUDIO_CAPTURE_PANE,
  MEETING_ENTRY,
  MOCK_NOTES,
  NO_NOTES,
  NOT_A_MEETING,
  NOT_IN_LIBRARY,
  NOTES_REASON,
  NOTES_WRITTEN,
  OTHERS_REASON,
  OTHERS_SILENT,
  SAVED_WRITING,
  notesFailed,
  othersNotCaptured,
} from '../../src/lib/mock';

// Meetings through the bridge, before the window offers them: the mock in the
// page answers like the core (crates/scriber-core/src/meeting.rs and
// dictation/meet.rs). The window's own meeting controls come later; these
// calls are what they will make.

/** What a scenario in the page found. */
interface Seen {
  snapshots: Record<string, unknown>[];
  errors: string[];
  entries: Record<string, unknown>[];
  copied: string[];
  panes: string[];
  exported: { path: string; markdown: string }[];
}

/** Runs the named scenario in the page against the mock bridge. */
async function scenario(page: import('@playwright/test').Page, name: string): Promise<Seen> {
  return page.evaluate(async (which) => {
    const url = '/src/lib/bridge.ts';
    type Bridge = Record<string, (...a: unknown[]) => Promise<unknown>>;
    const b = (await import(/* @vite-ignore */ url)) as Bridge;
    const call = async (fn: string, ...args: unknown[]): Promise<unknown> => {
      const f = b[fn];
      if (f === undefined) throw new Error(`no ${fn}`);
      return f(...args);
    };
    const handle = window.__mockBridge;
    if (handle === undefined) throw new Error('no mock');
    const seen = { snapshots: [] as Record<string, unknown>[], errors: [] as string[], entries: [] as Record<string, unknown>[], copied: handle.copied, panes: handle.panes, exported: handle.exported };
    const state = async (): Promise<Record<string, unknown>> => (await call('dictationState')) as Record<string, unknown>;
    const until = async (want: (s: Record<string, unknown>) => boolean): Promise<Record<string, unknown>> => {
      for (let i = 0; i < 400; i++) {
        const s = await state();
        if (want(s)) return s;
        await new Promise((resolve) => setTimeout(resolve, 5));
      }
      throw new Error('never');
    };
    const tried = async (fn: string, ...args: unknown[]): Promise<void> => {
      try {
        await call(fn, ...args);
        seen.errors.push('');
      } catch (e) {
        seen.errors.push(e instanceof Error ? e.message : String(e));
      }
    };
    const status = (s: Record<string, unknown>): string => ((s.entryStatus as { state?: string } | null)?.state ?? '');
    // Recorded time passes between the parts, so each part starts later than the last.
    const later = (): Promise<void> => new Promise((resolve) => setTimeout(resolve, 20));
    const meet = async (pause: boolean): Promise<Record<string, unknown>> => {
      await call('act', 'new');
      seen.snapshots.push((await call('meetingRecord')) as Record<string, unknown>);
      await later();
      handle.split();
      await later();
      if (pause) {
        await call('act', 'pause');
        await call('act', 'resume');
        await later();
      }
      await call('act', 'done');
      const finished = await until((s) => s.phase === 'finished');
      seen.snapshots.push(finished);
      return finished;
    };
    if (which === 'full') {
      await tried('meetingRecord');
      const finished = await meet(true);
      const id = finished.archived as string;
      seen.snapshots.push(await until((s) => status(s) === 'done'));
      seen.entries = (await call('libraryList')) as Record<string, unknown>[];
      await call('notesCopy', id);
      await call('libraryExport', id, 'A meeting');
      await call('audioCaptureOpen');
      await tried('meetingRecord');
      await tried('libraryCleanAgain', id);
      await tried('libraryTranscribeAgain', id);
      const dictation = seen.entries.find((e) => e.kind === 'dictation')?.id as string;
      await tried('notesWrite', dictation);
      await tried('notesCopy', dictation);
      seen.snapshots.push((await call('notesWrite', id)) as Record<string, unknown>);
      seen.snapshots.push(await until((s) => status(s) === 'done'));
    } else if (which === 'others-fail') {
      await meet(false);
    } else if (which === 'silent') {
      const finished = await meet(false);
      seen.snapshots.push(await until((s) => status(s) === 'failed'));
      await tried('notesCopy', finished.archived);
    } else if (which === 'later') {
      const first = ((await call('libraryList')) as { id: string }[])[0]?.id;
      await call('libraryCleanAgain', first);
      await meet(false);
    } else if (which === 'gone') {
      const finished = await meet(false);
      await call('libraryDelete', finished.archived);
      handle.release('notes');
      seen.snapshots.push(await until((s) => status(s) === 'failed'));
    } else if (which === 'clipboard') {
      const finished = await meet(false);
      await until((s) => status(s) === 'done');
      await tried('notesCopy', finished.archived);
    }
    return seen;
  }, name);
}

test('a meeting records two tracks, keeps a meeting entry and writes its notes', async ({ page }) => {
  await open(page, { library: '1' });
  const seen = await scenario(page, 'full');
  const [started, finished, noted, again, rewritten] = seen.snapshots;
  expect(seen.errors[0], 'not ready').toBe('Cannot record a meeting while idle.');
  expect(started).toMatchObject({ phase: 'recording', meeting: true, othersError: null });
  expect(finished?.text).toBe(
    'You: This is part 1 of the dictation.\n\nOthers: This is what the others said in part 2.\n\nYou: This is part 3 of the dictation.\n\nOthers: This is what the others said in part 4.\n\nYou: This is part 5 of the dictation.\n\nOthers: This is what the others said in part 6.',
  );
  expect(finished?.notice).toBe(SAVED_WRITING);
  expect(seen.copied[0], 'notes copied, the transcript never').toBe(MOCK_NOTES);
  expect(seen.copied).toHaveLength(1);
  expect(noted?.entryStatus).toEqual({ id: finished?.archived, state: 'done', text: NOTES_WRITTEN });
  const meeting = seen.entries.find((e) => e.id === finished?.archived);
  expect(meeting).toMatchObject({ kind: 'meeting', notes: MOCK_NOTES });
  expect(seen.exported[0]?.markdown).toContain('\n\n## Transcript\n\nYou: This is part 1');
  expect(seen.panes).toEqual([AUDIO_CAPTURE_PANE]);
  expect(seen.errors.slice(1)).toEqual(['Cannot record a meeting while finished.', MEETING_ENTRY, MEETING_ENTRY, NOT_A_MEETING, NO_NOTES]);
  expect(again?.entryStatus).toMatchObject({ state: 'working' });
  expect(rewritten?.entryStatus).toMatchObject({ state: 'done', text: NOTES_WRITTEN });
});

test('system audio that will not start leaves the microphone and says so', async ({ page }) => {
  await open(page, { others: 'fail' });
  const seen = await scenario(page, 'others-fail');
  expect(seen.snapshots[0]?.othersError).toBe(othersNotCaptured(OTHERS_REASON));
  expect(seen.snapshots[1]?.text).toBe('You: This is part 1 of the dictation. This is part 2 of the dictation.');
});

test('silent system audio is reported, and failed notes keep the transcript', async ({ page }) => {
  await open(page, { others: 'silent', notes: 'fail' });
  const seen = await scenario(page, 'silent');
  expect(seen.snapshots[1]?.othersError).toBe(OTHERS_SILENT);
  expect(seen.snapshots[1]?.text).toBe('You: This is part 1 of the dictation. This is part 3 of the dictation.');
  expect(seen.snapshots[2]?.entryStatus).toMatchObject({ state: 'failed', text: notesFailed(NOTES_REASON) });
  expect(seen.errors).toEqual([NO_NOTES]);
});

test('notes wait while another recording is redone', async ({ page }) => {
  await open(page, { library: '1', hold: 'cleanup' });
  const seen = await scenario(page, 'later');
  expect(seen.snapshots[1]?.notice).toBe('Meeting saved. Write its notes once the other recording is done.');
});

test('notes for a meeting that went to the Trash are dropped', async ({ page }) => {
  await open(page, { hold: 'notes' });
  const seen = await scenario(page, 'gone');
  expect(seen.snapshots[2]?.entryStatus).toMatchObject({ state: 'failed', text: NOT_IN_LIBRARY });
});

test('notes that cannot be copied say why', async ({ page }) => {
  await open(page, { clipboard: 'fail' });
  const seen = await scenario(page, 'clipboard');
  expect(seen.errors).toEqual(['Could not copy to the clipboard: pasteboard unavailable']);
});
