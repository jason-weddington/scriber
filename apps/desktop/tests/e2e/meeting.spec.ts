import type { Locator, Page } from '@playwright/test';

import { expect, test } from './fixtures';

import { button, copied, expectEveryItemReachable, expectNoShift, expectSameBox, hold, open, press, release, status } from './helpers';
import { MEETING_CONSENT, MEETING_HINT, NO_NOTES_YET } from '../../src/lib/format';
import {
  AUDIO_CAPTURE_PANE,
  MOCK_NOTES,
  NOTES_REASON,
  NOTES_WRITTEN,
  OTHERS_REASON,
  OTHERS_SILENT,
  SAVED_WRITING,
  WRITING_NOTES,
  notesFailed,
  othersNotCaptured,
} from '../../src/lib/mock';

// Meetings in the window: Record meeting beside Record (asking once for
// consent), the meeting recorder with its two meters, the finished meeting's
// Open meeting, and a meeting entry's notes (docs/design.md, "Meetings" and
// "UI"). The mock answers like the core (meeting-bridge.spec.ts pins that).

const YOU_THEN_OTHERS = /^You: This is part 1 of the dictation\.\n\nOthers: This is what the others said in part 2\./;

function consent(page: Page): Locator {
  return page.getByRole('dialog', { name: 'Record a meeting?' });
}

function meter(page: Page, who: 'You' | 'Others'): Locator {
  return page.locator(who === 'You' ? 'main .meter.labelled:not(.others)' : 'main .meter.others');
}

/** How many levels the meter's waveform has drawn so far. */
async function count(page: Page, who: 'You' | 'Others'): Promise<number> {
  return Number(await meter(page, who).locator('.wave').getAttribute('data-count'));
}

async function acts(page: Page): Promise<string[]> {
  return page.evaluate(() => [...(window.__mockBridge?.acts ?? [])]);
}

async function panes(page: Page): Promise<string[]> {
  return page.evaluate(() => [...(window.__mockBridge?.panes ?? [])]);
}

async function savedConsent(page: Page): Promise<boolean[]> {
  return page.evaluate(() => (window.__mockBridge?.saved ?? []).map((s) => s.meetingConsent));
}

/** Records a meeting (consent already given) and finishes it. */
async function meetingDone(page: Page, params: Record<string, string> = {}): Promise<void> {
  await open(page, { meetingConsent: '1', ...params });
  await press(page, 'New', 'Record meeting');
  await expect(status(page)).toContainText('Recording.');
  await press(page, 'Done');
  await expect(page.getByRole('textbox', { name: 'Transcript' })).toHaveValue(YOU_THEN_OTHERS);
}

test('ready offers Record meeting beside Record, with the earphones hint, and no key for it', async ({ page }) => {
  await open(page);
  await press(page, 'New');
  const meeting = button(page, 'Record meeting');
  await expect(meeting).toBeVisible();
  await expect(meeting).toHaveClass(/secondary/);
  await expect(meeting).not.toHaveAttribute('aria-keyshortcuts');
  await expect(meeting).toHaveAttribute('aria-haspopup', 'dialog');
  await expect(page.locator('main .hint')).toHaveText(MEETING_HINT);
  const r = await button(page, 'Record').boundingBox();
  const m = await meeting.boundingBox();
  expect((m?.x ?? 0) > (r?.x ?? 0), 'after Record').toBe(true);
  expect(m?.y).toBe(r?.y);
  // Space is still Record, a dictation.
  await page.keyboard.press('Space');
  await expect(status(page)).toContainText('Recording.');
  await expect(page.locator('.band .meeting-label')).toHaveCount(0);
  await expect(page.locator('main .meter')).toHaveCount(1);
  await expect(page.locator('main .hint')).toHaveCount(0);
});

test('Record meeting waits for the speech model like Record', async ({ page }) => {
  await open(page, { model: 'download' });
  await hold(page, 'download');
  await press(page, 'New');
  await expect(button(page, 'Record meeting')).toBeDisabled();
  await expect(button(page, 'Record')).toBeDisabled();
  await release(page, 'download');
  await expect(button(page, 'Record meeting')).toBeEnabled();
});

test('the first meeting asks for consent; I understand saves it and records, and the next meeting does not ask', async ({ page }) => {
  await open(page);
  await press(page, 'New', 'Record meeting');
  const dialog = consent(page);
  await expect(dialog).toBeVisible();
  await expect(dialog).toContainText(MEETING_CONSENT);
  await expect(dialog.getByRole('button', { name: 'Cancel' })).toBeFocused();
  // The window's keys wait while it is open.
  await page.keyboard.press('Meta+n');
  await expect(dialog).toBeVisible();
  expect(await acts(page)).toEqual(['new']);
  await dialog.getByRole('button', { name: 'I understand' }).click();
  await expect(dialog).toBeHidden();
  await expect(status(page)).toContainText('Recording.');
  expect(await savedConsent(page)).toEqual([true]);
  expect(await acts(page)).toEqual(['new', 'recordMeeting']);
  await expect(page.locator('.band .meeting-label')).toHaveText('Meeting');
  await press(page, 'Discard');
  await expect(button(page, 'Record meeting')).not.toHaveAttribute('aria-haspopup');
  await press(page, 'Record meeting');
  await expect(status(page)).toContainText('Recording.');
  await expect(consent(page)).toBeHidden();
  expect(await savedConsent(page), 'saved once').toEqual([true]);
});

test('Cancel or Escape records nothing, and the focus goes back to Record meeting', async ({ page }) => {
  await open(page);
  await press(page, 'New');
  await button(page, 'Record meeting').focus();
  await page.keyboard.press('Enter');
  await expect(consent(page)).toBeVisible();
  await page.keyboard.press('Enter');
  await expect(consent(page), 'Return is Cancel, which has the focus').toBeHidden();
  await expect(button(page, 'Record meeting')).toBeFocused();
  await press(page, 'Record meeting');
  await expect(consent(page)).toBeVisible();
  await page.keyboard.press('Escape');
  await expect(consent(page)).toBeHidden();
  await press(page, 'Record meeting');
  await consent(page).getByRole('button', { name: 'Cancel' }).click();
  await expect(consent(page)).toBeHidden();
  await expect(status(page)).toHaveText('Click Record and start talking.');
  expect(await acts(page)).toEqual(['new']);
  expect(await savedConsent(page)).toEqual([]);
});

test('a consent that cannot be saved records nothing, says why and asks again next time', async ({ page }) => {
  await open(page, { fail: 'settings_set' });
  await press(page, 'New', 'Record meeting');
  await consent(page).getByRole('button', { name: 'I understand' }).click();
  await expect(page.locator('main .status-row [role="alert"]')).toHaveText('Mock failure: settings_set');
  expect(await acts(page)).toEqual(['new']);
  await press(page, 'Record meeting');
  await expect(consent(page)).toBeVisible();
});

test('a meeting shows Meeting in the band and two labelled meters, You and Others, that both move', async ({ page }) => {
  await open(page, { meetingConsent: '1' });
  await press(page, 'New', 'Record meeting');
  await expect(page.locator('.band .meeting-label')).toHaveText('Meeting');
  await expect(page.locator('.band .meeting-label')).toHaveClass(/\blive\b/);
  await expect(page.locator('.band .time')).toBeVisible();
  await expect(meter(page, 'You').locator('.meter-label')).toHaveText('You');
  await expect(meter(page, 'Others').locator('.meter-label')).toHaveText('Others');
  await expect.poll(() => count(page, 'You')).toBeGreaterThan(3);
  await expect.poll(() => count(page, 'Others')).toBeGreaterThan(3);
  await expect(meter(page, 'Others')).toContainText('Others: The other apps are playing sound.');
  await expect(meter(page, 'You')).toContainText('You: The microphone is picking up sound.');
  // The two meters stack, You above Others, at the same width.
  const you = await meter(page, 'You').boundingBox();
  const others = await meter(page, 'Others').boundingBox();
  expect((others?.y ?? 0) >= (you?.y ?? 0) + (you?.height ?? 0)).toBe(true);
  expect(others?.width).toBe(you?.width);
  const bars = meter(page, 'Others').locator('.bar');
  await expect.poll(() => bars.evaluateAll((els) => els.filter((e) => e.getBoundingClientRect().height > 4).length)).toBeGreaterThan(0);
});

test('Pause freezes both meters, Resume moves them on, Done finishes the meeting without copying it', async ({ page }) => {
  await open(page, { meetingConsent: '1' });
  await press(page, 'New', 'Record meeting');
  await expect.poll(() => count(page, 'Others')).toBeGreaterThan(2);
  await press(page, 'Pause');
  await expect(page.locator('main .meter.frozen')).toHaveCount(2);
  await expect(page.locator('.band .meeting-label')).not.toHaveClass(/\blive\b/);
  await expect(meter(page, 'Others')).toContainText("The other apps' sound is off while paused.");
  const [you, others] = [await count(page, 'You'), await count(page, 'Others')];
  await page.waitForTimeout(200);
  expect([await count(page, 'You'), await count(page, 'Others')], 'frozen').toEqual([you, others]);
  await press(page, 'Resume');
  await expect.poll(() => count(page, 'Others')).toBeGreaterThan(others);
  await press(page, 'Done');
  const transcript = page.getByRole('textbox', { name: 'Transcript' });
  await expect(transcript).toHaveValue(/^You: This is part 1 of the dictation\.\n\nOthers: This is what the others said in part 2\.\n\nYou: This is part 3/);
  await expect(status(page)).toHaveText(SAVED_WRITING);
  await expect(page.locator('main .meter')).toHaveCount(0);
  await expect(page.locator('.band .meeting-label'), 'still a meeting until New').toBeVisible();
  expect(await copied(page), 'a meeting is never copied by itself').toEqual([]);
  await press(page, 'New');
  await expect(page.locator('.band .meeting-label')).toHaveCount(0);
});

test('when the others cannot be heard the status row says so, with Open System Settings…', async ({ page }) => {
  await open(page, { meetingConsent: '1', others: 'fail' });
  await press(page, 'New', 'Record meeting');
  const alert = page.locator('main .status-row [role="alert"]');
  await expect(alert).toHaveText(othersNotCaptured(OTHERS_REASON));
  await expect(meter(page, 'Others'), 'the second meter keeps its place').toBeVisible();
  await expect(meter(page, 'Others')).toContainText("Others: The other apps' sound is not being captured.");
  await expect.poll(() => count(page, 'You')).toBeGreaterThan(2);
  expect(await count(page, 'Others'), 'nothing heard').toBe(0);
  await press(page, 'Open System Settings…');
  expect(await panes(page)).toEqual([AUDIO_CAPTURE_PANE]);
  await expect(alert).toHaveText(othersNotCaptured(OTHERS_REASON));
});

test('Open System Settings… that fails says why', async ({ page }) => {
  await open(page, { meetingConsent: '1', others: 'fail', fail: 'openAudioCapture' });
  await press(page, 'New', 'Record meeting');
  await press(page, 'Open System Settings…');
  await expect(page.locator('main .status-row [role="alert"]')).toHaveText('Mock failure: openAudioCapture');
});

test('a meeting whose system audio was silent says so once finished, with Open System Settings…', async ({ page }) => {
  await open(page, { meetingConsent: '1', others: 'silent' });
  await press(page, 'New', 'Record meeting');
  await expect.poll(() => count(page, 'Others'), 'zeros are still levels').toBeGreaterThan(2);
  await expect(meter(page, 'Others')).toContainText('Others: Listening for sound from the other apps.');
  await expect(page.locator('main .status-row [role="alert"]')).toHaveCount(0);
  await press(page, 'Done');
  await expect(page.getByRole('textbox', { name: 'Transcript' })).toHaveValue('You: This is part 1 of the dictation.');
  await expect(page.locator('main .status-row [role="alert"]')).toHaveText(OTHERS_SILENT);
  await press(page, 'Open System Settings…');
  expect(await panes(page)).toEqual([AUDIO_CAPTURE_PANE]);
});

test('Open meeting shows the finished meeting in the library; a dictation offers none', async ({ page }) => {
  await open(page);
  await press(page, 'New', 'Record', 'Done');
  await expect(page.getByRole('textbox', { name: 'Transcript' })).toHaveValue(/^This is part 1/);
  await expect(button(page, 'Open meeting')).toHaveCount(0);
  await open(page, { meetingConsent: '1' });
  await press(page, 'New', 'Record meeting', 'Done');
  await press(page, 'Open meeting');
  await expect(page.locator('#library li button[aria-current="true"]')).toHaveCount(1);
  await expect(page.getByRole('heading', { level: 3, name: 'Notes' })).toBeVisible();
  await expect(page.getByRole('textbox', { name: 'Transcript' })).toHaveValue(YOU_THEN_OTHERS);
});

test('the notes are written while shown, drawn as headings, lists and bold, with any markup as text', async ({ page }) => {
  await open(page, { meetingConsent: '1' });
  await hold(page, 'notes');
  await press(page, 'New', 'Record meeting', 'Done');
  await press(page, 'Open meeting');
  const notes = page.locator('main .notes');
  await expect(notes.locator('.notes-none p')).toHaveText(WRITING_NOTES);
  await expect(page.locator('main .entry-status')).toHaveText(WRITING_NOTES);
  await expect(button(page, 'Write notes')).toBeDisabled();
  await expect(button(page, 'Copy notes')).toHaveCount(0);
  const transcriptBox = page.locator('main .transcript-box');
  await expectNoShift(page, transcriptBox, async () => {
    await release(page, 'notes');
    await expect(page.getByRole('region', { name: 'Meeting notes' })).toBeVisible();
  });
  await expect(page.locator('main .entry-status')).toHaveText(NOTES_WRITTEN);
  const body = page.getByRole('region', { name: 'Meeting notes' });
  await expect(body.locator('h4')).toHaveText(['Summary', 'Decisions', 'Action items', 'Open questions']);
  await expect(body.locator('li')).toHaveCount(7);
  await expect(body.locator('strong')).toHaveText(['the launch plan', 'Friday']);
  await expect(body.locator('p')).toHaveText('A mock meeting about the launch plan. Nobody typed <img src=x onerror=alert(1)> on purpose.');
  await expect(body.locator('img'), 'markup in the notes is never HTML').toHaveCount(0);
  await expect(page.locator('main img')).toHaveCount(0);
  // A meeting is never cleaned up or transcribed again (the core refuses both).
  await expect(page.getByRole('button', { name: 'Clean up again with local AI' })).toHaveCount(0);
  await expect(page.getByRole('button', { name: 'Transcribe again' })).toHaveCount(0);
  await expect(page.getByRole('button', { name: 'Edit transcript' })).toBeVisible();
});

test('Write notes again writes them again, waiting while it runs', async ({ page }) => {
  await meetingDone(page);
  await press(page, 'Open meeting');
  await expect(page.getByRole('region', { name: 'Meeting notes' })).toBeVisible();
  await hold(page, 'notes');
  await press(page, 'Write notes again');
  await expect(page.locator('main .entry-status')).toHaveText(WRITING_NOTES);
  await expect(button(page, 'Write notes again')).toBeDisabled();
  await expect(page.getByRole('region', { name: 'Meeting notes' }), 'the notes stay while they are written again').toBeVisible();
  await release(page, 'notes');
  await expect(page.locator('main .entry-status')).toHaveText(NOTES_WRITTEN);
  await expect(button(page, 'Write notes again')).toBeEnabled();
  expect((await acts(page)).filter((a) => a === 'writeNotes')).toHaveLength(1);
});

test('notes that fail say why in the notes pane and the status row; Write notes tries again', async ({ page }) => {
  await open(page, { meetingConsent: '1', notes: 'fail' });
  await hold(page, 'notes');
  await press(page, 'New', 'Record meeting', 'Done');
  await press(page, 'Open meeting');
  await expect(page.locator('main .notes-none p')).toHaveText(WRITING_NOTES);
  await release(page, 'notes');
  const failed = notesFailed(NOTES_REASON);
  await expect(page.locator('main .notes-none p')).toHaveText(failed);
  await expect(page.locator('main .status-row [role="alert"]'), 'said once, as it happens').toHaveText(failed);
  await expect(button(page, 'Copy notes')).toHaveCount(0);
  await hold(page, 'notes');
  await press(page, 'Write notes');
  await expect(page.locator('main .notes-none p')).toHaveText(WRITING_NOTES);
  await release(page, 'notes');
  await expect(page.locator('main .notes-none p')).toHaveText(failed);
  // Shown again later, the pane still says why.
  await press(page, 'New');
  await page.locator('#library li').first().getByRole('button').first().click();
  await expect(page.locator('main .notes-none p')).toHaveText(failed);
});

test('a meeting with no notes and nothing to say why says it has none yet', async ({ page }) => {
  await open(page, { meetingConsent: '1', library: '1' });
  await hold(page, 'cleanup');
  // Another redo runs, so the meeting's notes wait (the core's NOTES_LATER).
  await page.locator('#library li').first().getByRole('button').first().click();
  await press(page, 'Clean up again with local AI');
  await press(page, 'New', 'Record meeting', 'Done');
  await expect(status(page)).toHaveText('Meeting saved. Write its notes once the other recording is done.');
  await press(page, 'Open meeting');
  await expect(page.locator('main .notes-none p')).toHaveText(NO_NOTES_YET);
  await expect(button(page, 'Write notes')).toBeDisabled();
  await release(page, 'cleanup');
  await expect(button(page, 'Write notes')).toBeEnabled();
  await press(page, 'Write notes');
  await expect(page.getByRole('region', { name: 'Meeting notes' })).toBeVisible();
});

test('Copy notes puts the notes on the clipboard and says so; a failed copy says why', async ({ page }) => {
  await meetingDone(page);
  await press(page, 'Open meeting');
  await expect(page.getByRole('region', { name: 'Meeting notes' })).toBeVisible();
  await press(page, 'Copy notes');
  await expect(page.locator('main .entry-status')).toHaveText('Copied to the clipboard.');
  expect(await copied(page)).toEqual([MOCK_NOTES]);
  await meetingDone(page, { clipboard: 'fail' });
  await press(page, 'Open meeting');
  await expect(page.getByRole('region', { name: 'Meeting notes' })).toBeVisible();
  await press(page, 'Copy notes');
  await expect(page.locator('main .status-row [role="alert"]')).toHaveText('Could not copy to the clipboard: pasteboard unavailable');
});

test('a meeting row in the drawer carries the meeting glyph, named Meeting; a dictation row does not', async ({ page }) => {
  await open(page, { meetingConsent: '1', library: '1' });
  await press(page, 'New', 'Record meeting', 'Done');
  await expect(page.locator('#library li')).toHaveCount(2);
  const [meetingRow, dictationRow] = [page.locator('#library li').first(), page.locator('#library li').nth(1)];
  await expect(meetingRow.locator('.entry-kind')).toHaveAttribute('title', 'Meeting');
  await expect(meetingRow.getByRole('button').first()).toHaveAccessibleName(/Meeting, \d+:\d\d [AP]M$/);
  await expect(dictationRow.locator('.entry-kind')).toHaveCount(0);
  await expect(dictationRow.getByRole('button').first()).not.toHaveAccessibleName(/Meeting/);
  await page.getByRole('button', { name: 'Select recordings' }).click();
  await expect(page.locator('#library li.checkable').first().locator('.entry-kind')).toHaveCount(1);
  await expect(page.locator('#library li.checkable').nth(1).locator('.entry-kind')).toHaveCount(0);
  // A dictation entry keeps its redos.
  await page.getByRole('button', { name: 'Select recordings' }).click();
  await dictationRow.getByRole('button').first().click();
  await expect(page.getByRole('button', { name: 'Transcribe again' })).toBeVisible();
  await expect(page.getByRole('heading', { name: 'Notes' })).toHaveCount(0);
});

test('long notes scroll inside the notes pane, every line reachable', async ({ page }) => {
  await page.setViewportSize({ width: 760, height: 420 });
  await meetingDone(page);
  await press(page, 'Open meeting');
  const body = page.getByRole('region', { name: 'Meeting notes' });
  await expect(body).toBeVisible();
  expect(await body.evaluate((e) => e.scrollHeight > e.clientHeight), 'the fixture overflows').toBe(true);
  await expectEveryItemReachable(body.locator('h4, p, li'));
});

test.describe('no layout shift in the meeting recorder', () => {
  for (const size of [
    { width: 760, height: 560 },
    { width: 520, height: 380 },
  ]) {
    test(`${String(size.width)}x${String(size.height)}: recording, paused and resumed keep the controls, the status row and both meters`, async ({ page }) => {
      await page.setViewportSize(size);
      await open(page, { meetingConsent: '1' });
      // Held, so no text so far appears under the meters (it takes their room in a dictation too).
      await hold(page, 'transcribe');
      await press(page, 'New', 'Record meeting');
      await expect.poll(() => count(page, 'Others')).toBeGreaterThan(1);
      for (const target of [page.locator('main .controls'), page.locator('main .status-row'), meter(page, 'You'), meter(page, 'Others')]) {
        await expectNoShift(page, target, async () => {
          await press(page, 'Pause');
          await expect(page.locator('main .meter.frozen')).toHaveCount(2);
          await press(page, 'Resume');
          await expect(page.locator('main .meter.frozen')).toHaveCount(0);
        });
      }
    });

    test(`${String(size.width)}x${String(size.height)}: the others not heard takes the status row, the second meter keeping its place`, async ({ browser }) => {
      const heard = await browser.newPage({ viewport: size });
      const unheard = await browser.newPage({ viewport: size });
      await open(heard, { meetingConsent: '1' });
      await open(unheard, { meetingConsent: '1', others: 'fail' });
      for (const p of [heard, unheard]) await press(p, 'New', 'Record meeting');
      await expect(unheard.locator('main .status-row [role="alert"]')).toBeVisible();
      await expectSameBox(meter(heard, 'Others'), meter(unheard, 'Others'));
      await expectSameBox(heard.locator('main .controls'), unheard.locator('main .controls'));
      await expectSameBox(heard.locator('main .status-row'), unheard.locator('main .status-row'));
      await heard.close();
      await unheard.close();
    });
  }
});
