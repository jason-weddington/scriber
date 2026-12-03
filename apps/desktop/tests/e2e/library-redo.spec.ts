import type { Page } from '@playwright/test';

import { expect, test } from './fixtures';

import { button, expectNoShift, hold, open, press, release } from './helpers';

// Transcript tools for a shown library entry: Edit (Save, ⌘S or ⌘↩; Cancel or
// Escape; an unsaved edit asks before it is left), Clean up again and
// Transcribe again in the background (the core's entryStatus in the status
// row), and Show changes, the word-level changes from Whisper's text, which
// the finished session offers too. The mock answers like the core
// (src/lib/mock.ts): preloaded entry k's transcript is "This is preloaded
// recording number k."; with ?raw=1 its Whisper text is the same in lower
// case without the final period; a redo's transcription hears "This
// recording, heard again." and its cleanup answers its text unchanged.

const HEARD_AGAIN = 'This recording, heard again.';

test.use({ timezoneId: 'UTC' });

test.beforeEach(async ({ page }) => {
  await page.clock.setFixedTime(Date.UTC(2026, 9, 26, 14, 3, 9));
});

function rows(page: Page) {
  return page.locator('#library li');
}

function mainButton(page: Page, name: string) {
  return page.getByRole('main').getByRole('button', { name, exact: true });
}

function box(page: Page) {
  return page.locator('#entry-transcript');
}

function entryStatus(page: Page) {
  return page.locator('.entry-status');
}

function changes(page: Page) {
  return page.getByRole('region', { name: "Changes from Whisper's text" });
}

function discard(page: Page) {
  return page.getByRole('dialog', { name: 'Discard your edits?' });
}

async function show(page: Page, row = 0): Promise<void> {
  await rows(page).nth(row).getByRole('button').first().click();
  await expect(box(page)).toBeVisible();
}

test('Edit makes the transcript editable; Save writes it, learns, and offers its changes', async ({ page }) => {
  await open(page, { library: '2' });
  await show(page);
  await expect(box(page)).toHaveAttribute('readonly', '');
  await expect(mainButton(page, 'Show changes'), 'no raw text yet').toHaveCount(0);
  await mainButton(page, 'Edit transcript').click();
  await expect(box(page)).toBeFocused();
  await expect(box(page)).not.toHaveAttribute('readonly');
  await expect(mainButton(page, 'Save')).toHaveAttribute('aria-keyshortcuts', 'Meta+S Meta+Enter');
  await expect(mainButton(page, 'Cancel')).toHaveAttribute('aria-keyshortcuts', 'Escape');
  await box(page).fill('This is the Tightbeam recording number 1.');
  await mainButton(page, 'Save').click();
  await expect(entryStatus(page)).toHaveText('Saved.');
  await expect(box(page)).toHaveValue('This is the Tightbeam recording number 1.');
  await expect(box(page)).toHaveAttribute('readonly', '');
  await show(page, 1);
  await show(page, 0);
  await expect(box(page), 'read back from the library').toHaveValue('This is the Tightbeam recording number 1.');
  await mainButton(page, 'Show changes').click();
  await expect(mainButton(page, 'Show changes')).toHaveAttribute('aria-pressed', 'true');
  await expect(changes(page).locator('del')).toHaveText(['Removed: preloaded ']);
  await expect(changes(page).locator('ins')).toHaveText(['Added: the Tightbeam ']);
  await expect(changes(page)).toContainText('This is');
  await mainButton(page, 'Show changes').click();
  await expect(changes(page)).toHaveCount(0);
  await expect(box(page)).toBeVisible();
  await mainButton(page, 'Edit transcript').click();
  await box(page).fill('This is the tightbeam recording number 1.');
  await page.keyboard.press('Meta+s');
  await expect(entryStatus(page)).toHaveText('Saved. Learned: tightbeam.');
  await mainButton(page, 'Edit transcript').click();
  await box(page).fill('Edited with return.');
  await page.keyboard.press('Meta+Enter');
  await expect(box(page)).toHaveValue('Edited with return.');
  await expect(entryStatus(page)).toHaveText('Saved.');
});

test('Escape or Cancel leaves the transcript as it was; an unchanged Save writes nothing', async ({ page }) => {
  await open(page, { library: '1' });
  await show(page);
  await mainButton(page, 'Edit transcript').click();
  await box(page).fill('Thrown away.');
  await page.keyboard.press('Escape');
  await expect(box(page)).toHaveValue('This is preloaded recording number 1.');
  await expect(box(page)).toHaveAttribute('readonly', '');
  await mainButton(page, 'Edit transcript').click();
  await box(page).fill('Also thrown away.');
  await mainButton(page, 'Cancel').click();
  await expect(box(page)).toHaveValue('This is preloaded recording number 1.');
  await mainButton(page, 'Edit transcript').click();
  await mainButton(page, 'Save').click();
  await expect(entryStatus(page)).toHaveText('No changes to save.');
});

test('leaving an unsaved edit asks first: Keep editing keeps it, Discard goes on', async ({ page }) => {
  await open(page, { library: '2' });
  await show(page);
  await mainButton(page, 'Edit transcript').click();
  await box(page).fill('Unsaved words.');
  await rows(page).nth(1).getByRole('button').first().click();
  await expect(discard(page)).toBeVisible();
  await expect(discard(page).getByRole('button', { name: 'Keep editing' })).toBeFocused();
  await page.keyboard.press('Meta+n');
  await expect(discard(page), 'no shortcut acts behind it').toBeVisible();
  await discard(page).getByRole('button', { name: 'Keep editing' }).click();
  await expect(discard(page)).toBeHidden();
  await expect(box(page)).toHaveValue('Unsaved words.');
  await rows(page).nth(1).getByRole('button').first().click();
  await discard(page).getByRole('button', { name: 'Discard' }).click();
  await expect(discard(page)).toBeHidden();
  await expect(box(page)).toHaveValue('This is preloaded recording number 2.');
  await mainButton(page, 'Edit transcript').click();
  await box(page).fill('More unsaved words.');
  await box(page).press('Meta+n');
  await expect(discard(page)).toBeVisible();
  await discard(page).getByRole('button', { name: 'Discard' }).click();
  await expect(box(page), 'back to the recorder').toHaveCount(0);
  await expect(button(page, 'Record')).toBeVisible();
  await show(page);
  await mainButton(page, 'Edit transcript').click();
  await box(page).fill('Changed.');
  await page.getByRole('button', { name: 'New' }).click();
  await expect(discard(page)).toBeVisible();
  await page.keyboard.press('Escape');
  await expect(discard(page)).toBeHidden();
  await expect(box(page)).toHaveValue('Changed.');
  await mainButton(page, 'Cancel').click();
  await rows(page).nth(1).getByRole('button').first().click();
  await expect(discard(page), 'nothing unsaved, nothing asked').toBeHidden();
  await expect(box(page)).toHaveValue('This is preloaded recording number 2.');
});

test('Transcribe again runs in the background, says so, and shows the new transcript', async ({ page }) => {
  await open(page, { library: '2', hold: 'transcribe' });
  await show(page);
  await mainButton(page, 'Transcribe again').click();
  await expect(entryStatus(page)).toHaveText('Transcribing this recording again…');
  for (const name of ['Transcribe again', 'Clean up again with local AI', 'Edit transcript']) await expect(mainButton(page, name), name).toBeDisabled();
  await show(page, 1);
  await expect(entryStatus(page), 'another entry says nothing').toHaveText('');
  await show(page, 0);
  await expect(entryStatus(page), 'the entry redone says so again').toHaveText('Transcribing this recording again…');
  await release(page, 'transcribe');
  await expect(entryStatus(page)).toHaveText('Transcribed again.');
  await expect(box(page)).toHaveValue(HEARD_AGAIN);
  await expect(mainButton(page, 'Show changes'), 'it keeps raw text now').toBeVisible();
  await expect(mainButton(page, 'Transcribe again')).toBeEnabled();
});

test('Clean up again runs from Whisper’s text', async ({ page }) => {
  await open(page, { library: '1', raw: '1' });
  await show(page);
  await mainButton(page, 'Clean up again with local AI').click();
  await expect(entryStatus(page)).toHaveText('Cleaned up again.');
  await expect(box(page)).toHaveValue('this is preloaded recording number 1');
  await mainButton(page, 'Clean up again with local AI').click();
  await expect(entryStatus(page)).toHaveText('Cleanup changed nothing.');
});

test('a failed redo says why and changes nothing', async ({ page }) => {
  await open(page, { library: '1', redo: 'fail' });
  await show(page);
  await mainButton(page, 'Transcribe again').click();
  await expect(page.getByRole('main').getByRole('alert')).toHaveText('Could not transcribe this recording again: model exploded.');
  await expect(box(page)).toHaveValue('This is preloaded recording number 1.');
});

test('a redo is refused while dictating', async ({ page }) => {
  await open(page, { library: '1' });
  await show(page);
  await page.evaluate(async () => window.__mockBridge?.menuRecord());
  await mainButton(page, 'Clean up again with local AI').click();
  await expect(page.getByRole('main').getByRole('alert')).toHaveText('Finish or discard the dictation first, then clean up the recording again.');
});

test('an entry without audio cannot be transcribed again', async ({ page }) => {
  await open(page, { library: '1', audio: 'none' });
  await show(page);
  await expect(mainButton(page, 'Transcribe again')).toBeDisabled();
});

test('the finished session shows its changes when the transcript is not what Whisper heard', async ({ page }) => {
  await open(page);
  await press(page, 'New', 'Record', 'Done');
  const transcript = page.locator('#transcript');
  await expect(transcript).toHaveValue('This is part 1 of the dictation.');
  await expect(button(page, 'Show changes'), 'nothing changed').toHaveCount(0);
  await expectNoShift(page, transcript, async () => {
    await transcript.fill('This is part one of the dictation.');
    await press(page, 'Copy');
    await expect(button(page, 'Show changes')).toBeVisible();
  });
  await button(page, 'Show changes').click();
  await expect(changes(page).locator('del')).toHaveText(['Removed: 1 ']);
  await expect(changes(page).locator('ins')).toHaveText(['Added: one ']);
  await button(page, 'Show changes').click();
  await expect(transcript).toBeVisible();
  await button(page, 'Show changes').click();
  await expect(changes(page)).toBeVisible();
  await press(page, 'New');
  await expect(changes(page)).toHaveCount(0);
});

test('a redo coming and going moves nothing in the entry', async ({ page }) => {
  await open(page, { library: '1', raw: '1', hold: 'cleanup' });
  await show(page);
  await expectNoShift(page, page.locator('.transcript-box'), async () => {
    await expectNoShift(page, page.locator('.transcript-head'), async () => {
      await mainButton(page, 'Clean up again with local AI').click();
      await expect(entryStatus(page)).toHaveText('Cleaning up this recording with local AI…');
      await release(page, 'cleanup');
      await expect(entryStatus(page)).toHaveText('Cleaned up again.');
    });
  });
  await expectNoShift(page, page.locator('.transcript-box'), async () => {
    await mainButton(page, 'Edit transcript').click();
    await expect(mainButton(page, 'Save')).toBeVisible();
  });
  await expectNoShift(page, page.locator('.transcript-box'), async () => {
    await mainButton(page, 'Cancel').click();
    await expect(mainButton(page, 'Edit transcript')).toBeVisible();
  });
  await expectNoShift(page, page.locator('.transcript-box'), async () => {
    await mainButton(page, 'Show changes').click();
    await expect(changes(page)).toBeVisible();
    await expect(changes(page), 'all of it kept').toHaveText('this is preloaded recording number 1');
    await expect(changes(page).locator('ins, del')).toHaveCount(0);
  });
  await hold(page, 'dictation_act');
  await expectNoShift(page, page.locator('.transcript-box'), async () => {
    await mainButton(page, 'Show changes').click();
    await release(page, 'dictation_act');
    await expect(box(page)).toBeVisible();
  });
});

test('a failed save keeps the edit; a failed read after a redo, or a refused Show changes, says why', async ({ page }) => {
  await open(page, { library: '2', raw: '1', fail: 'editEntry' });
  await show(page);
  await mainButton(page, 'Edit transcript').click();
  await box(page).fill('Not saved.');
  await mainButton(page, 'Save').click();
  await expect(page.getByRole('main').getByRole('alert')).toHaveText('Mock failure: editEntry');
  await expect(box(page), 'still editing').toHaveValue('Not saved.');
  await expect(box(page)).not.toHaveAttribute('readonly');
  await mainButton(page, 'Cancel').click();
  await page.evaluate(() => {
    window.__mockBridge?.setFailing('library_get');
  });
  await mainButton(page, 'Transcribe again').click();
  await expect(page.getByRole('main').getByRole('alert')).toHaveText('Mock failure: library_get');
  await page.evaluate(() => {
    window.__mockBridge?.setFailing('showChanges');
  });
  await mainButton(page, 'Show changes').click();
  await expect(page.getByRole('main').getByRole('alert')).toHaveText('Mock failure: showChanges');
  await expect(mainButton(page, 'Show changes')).toHaveAttribute('aria-pressed', 'false');
});

test('the changes shown go when another entry is chosen or Edit is pressed', async ({ page }) => {
  await open(page, { library: '2', raw: '1' });
  await show(page);
  await mainButton(page, 'Show changes').click();
  await expect(changes(page)).toBeVisible();
  await show(page, 1);
  await expect(mainButton(page, 'Show changes')).toHaveAttribute('aria-pressed', 'false');
  await mainButton(page, 'Show changes').click();
  await expect(changes(page)).toBeVisible();
  await mainButton(page, 'Edit transcript').click();
  await expect(changes(page)).toHaveCount(0);
  await expect(box(page)).toBeFocused();
  await page.keyboard.down('Meta');
  await page.keyboard.down('s');
  await page.keyboard.down('s');
  await page.keyboard.up('s');
  await page.keyboard.up('Meta');
  await expect(entryStatus(page), 'saved once').toHaveText('No changes to save.');
  expect(await page.evaluate(() => window.__mockBridge?.acts.filter((a) => a === 'editEntry').length)).toBe(1);
});
