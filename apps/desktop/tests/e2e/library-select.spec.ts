import type { Page } from '@playwright/test';

import { expect, test } from './fixtures';

import { button, expectEveryItemReachable, hold, open, press, release, status } from './helpers';

// Deleting several recordings at once, Undo after any delete, and the
// automatic clearing of old recordings. The drawer's Select toggle turns each
// row into a checkbox, with a bar under the list ("N selected", Move to Trash,
// Cancel); one confirmation covers them all. After a delete the status row
// says "Moved to the Trash." beside Undo for 8 s, then the mock's core sends
// the held entries on to the Trash (window.__mockBridge.trashed).

test.use({ timezoneId: 'UTC' });
// Preloaded entries are 09:00, 08:59, 08:58 ... on 2026-10-26 (local, here UTC).
const NOW = Date.UTC(2026, 9, 26, 14, 3, 9);
const IDLE = 'Click New to start a dictation.';

function rows(page: Page) {
  return page.locator('#library li');
}

function drawer(page: Page) {
  return page.getByRole('navigation', { name: 'Recordings' });
}

function toggle(page: Page) {
  return drawer(page).getByRole('button', { name: 'Select recordings' });
}

function bar(page: Page) {
  return drawer(page).getByRole('group', { name: 'Selected recordings' });
}

function boxes(page: Page) {
  return drawer(page).getByRole('checkbox');
}

function confirmation(page: Page) {
  return page.locator('dialog.confirm');
}

function undo(page: Page) {
  return page.getByRole('main').getByRole('button', { name: 'Undo' });
}

async function acts(page: Page): Promise<string[]> {
  return page.evaluate(() => [...(window.__mockBridge?.acts ?? [])]);
}

async function trashed(page: Page): Promise<string[]> {
  return page.evaluate(() => [...(window.__mockBridge?.trashed ?? [])]);
}

/** Opens with the clock installed at NOW (timers too, so the Undo can be made to lapse). */
async function start(page: Page, params: Record<string, string>): Promise<void> {
  await page.clock.install({ time: NOW });
  await open(page, params);
}

test('Select turns the rows into checkboxes, the bar counts them, and Cancel ends it', async ({ page }) => {
  await start(page, { library: '3' });
  await expect(toggle(page)).toHaveAttribute('aria-pressed', 'false');
  await expect(bar(page)).toHaveCount(0);
  await toggle(page).click();
  await expect(toggle(page)).toHaveAttribute('aria-pressed', 'true');
  await expect(boxes(page)).toHaveCount(3);
  await expect(drawer(page).getByRole('button', { name: 'Move to Trash' })).toHaveCount(1);
  await expect(boxes(page).first()).toHaveAccessibleName('Preloaded recording number 1. 9:00 AM');
  await expect(bar(page)).toContainText('0 selected');
  await expect(bar(page).getByRole('button', { name: 'Move to Trash' })).toBeDisabled();
  await boxes(page).nth(0).check();
  await boxes(page).nth(2).check();
  await expect(bar(page)).toContainText('2 selected');
  await expect(bar(page).getByRole('button', { name: 'Move to Trash' })).toBeEnabled();
  await boxes(page).nth(0).uncheck();
  await expect(bar(page)).toContainText('1 selected');
  await bar(page).getByRole('button', { name: 'Cancel' }).click();
  await expect(bar(page)).toHaveCount(0);
  await expect(boxes(page)).toHaveCount(0);
  await expect(toggle(page)).toBeFocused();
  await toggle(page).click();
  await expect(bar(page), 'a new selection starts empty').toContainText('0 selected');
  await toggle(page).click();
  await expect(bar(page), 'the toggle ends it too').toHaveCount(0);
  expect(await acts(page)).toEqual([]);
});

test('the Select toggle waits for a recording', async ({ page }) => {
  await start(page, {});
  await expect(toggle(page)).toBeDisabled();
});

test('Escape ends selection, but not while the search clears itself or the confirmation is open', async ({ page }) => {
  await start(page, { library: '3' });
  await toggle(page).click();
  await boxes(page).first().check();
  const search = drawer(page).getByRole('searchbox', { name: 'Search recordings' });
  await search.fill('number 1');
  await search.press('Escape');
  await expect(search).toHaveValue('');
  await expect(bar(page), 'the search cleared, still selecting').toContainText('1 selected');
  await bar(page).getByRole('button', { name: 'Move to Trash' }).click();
  await expect(confirmation(page)).toBeVisible();
  await page.keyboard.press('Escape');
  await expect(confirmation(page)).toBeHidden();
  await expect(bar(page), 'the confirmation closed, still selecting').toContainText('1 selected');
  await page.keyboard.press('a');
  await expect(bar(page), 'another key does nothing').toBeVisible();
  await page.keyboard.press('Escape');
  await expect(bar(page)).toHaveCount(0);
  await expect(toggle(page)).toBeFocused();
  await page.keyboard.press('Escape');
  await expect(toggle(page), 'and Escape after it does nothing').toHaveAttribute('aria-pressed', 'false');
  expect(await acts(page)).toEqual([]);
});

test('three checked go to the Trash after one confirmation, and Undo brings them back', async ({ page }) => {
  await start(page, { library: '4' });
  await toggle(page).click();
  for (const i of [0, 1, 3]) await boxes(page).nth(i).check();
  await bar(page).getByRole('button', { name: 'Move to Trash' }).click();
  const dialog = page.getByRole('dialog', { name: 'Move 3 recordings to the Trash?' });
  await expect(dialog).toContainText('They go to the Trash with their transcripts and audio, and leave the library.');
  await expect(dialog.getByRole('button', { name: 'Cancel' })).toBeFocused();
  await dialog.getByRole('button', { name: 'Move to Trash' }).click();
  await expect(confirmation(page)).toBeHidden();
  await expect(rows(page).locator('.entry-time')).toHaveText(['8:58 AM']);
  await expect(bar(page), 'selection ends').toHaveCount(0);
  await expect(toggle(page)).toBeFocused();
  await expect(status(page)).toHaveText('Moved to the Trash.');
  await expect(status(page)).toHaveAttribute('title', 'Moved to the Trash.');
  await undo(page).click();
  await expect(rows(page)).toHaveCount(4);
  await expect(status(page)).toHaveText(IDLE);
  await expect(undo(page)).toHaveCount(0);
  expect(await acts(page)).toEqual(['deleteEntries', 'undoDelete']);
  await page.clock.runFor(10_000);
  expect(await acts(page), 'no finish after an Undo').toEqual(['deleteEntries', 'undoDelete']);
  expect(await trashed(page)).toEqual([]);
});

test('the Undo lapses after 8 s and the recordings go on to the Trash', async ({ page }) => {
  await start(page, { library: '3' });
  await toggle(page).click();
  await boxes(page).nth(0).check();
  await boxes(page).nth(1).check();
  await bar(page).getByRole('button', { name: 'Move to Trash' }).click();
  await confirmation(page).getByRole('button', { name: 'Move to Trash' }).click();
  await expect(undo(page)).toBeVisible();
  await page.clock.runFor(7_900);
  await expect(undo(page), 'still offered just before 8 s').toBeVisible();
  await page.clock.runFor(200);
  await expect(undo(page)).toHaveCount(0);
  await expect(status(page)).toHaveText(IDLE);
  await expect.poll(() => trashed(page)).toEqual(['library-trash/20261026-090000', 'library-trash/20261026-085900']);
  expect(await acts(page)).toEqual(['deleteEntries', 'finishDelete']);
});

test('a second delete restarts the Undo for itself', async ({ page }) => {
  await start(page, { library: '3' });
  await rows(page).first().getByRole('button', { name: 'Move to Trash' }).click();
  await confirmation(page).getByRole('button', { name: 'Move to Trash' }).click();
  await page.clock.runFor(5_000);
  await rows(page).first().getByRole('button', { name: 'Move to Trash' }).click();
  await confirmation(page).getByRole('button', { name: 'Move to Trash' }).click();
  await expect.poll(() => trashed(page), 'the first goes on at once').toEqual(['library-trash/20261026-090000']);
  await page.clock.runFor(5_000);
  await expect(undo(page), 'the second still has its Undo').toBeVisible();
  await undo(page).click();
  await expect(rows(page).locator('.entry-time')).toHaveText(['8:59 AM', '8:58 AM']);
});

test('one checked is asked about by name', async ({ page }) => {
  await start(page, { library: '2' });
  await toggle(page).click();
  await boxes(page).nth(1).check();
  await bar(page).getByRole('button', { name: 'Move to Trash' }).click();
  const dialog = page.getByRole('dialog', { name: 'Move this recording to the Trash?' });
  await expect(dialog).toContainText('“Preloaded recording number 2.” goes to the Trash');
  await dialog.getByRole('button', { name: 'Move to Trash' }).click();
  await expect(rows(page)).toHaveCount(1);
  expect(await acts(page)).toEqual(['deleteEntry']);
});

test('a delete that moves only some says how many, and still offers Undo', async ({ page }) => {
  await start(page, { library: '3', refuseMove: '20261026-085900' });
  await rows(page).nth(1).getByRole('button').first().click();
  await expect(page.getByRole('heading', { level: 2 })).toHaveText('Preloaded recording number 2.');
  await toggle(page).click();
  for (const i of [0, 1, 2]) await boxes(page).nth(i).check();
  await bar(page).getByRole('button', { name: 'Move to Trash' }).click();
  await confirmation(page).getByRole('button', { name: 'Move to Trash' }).click();
  const line = page.getByRole('main').locator('.entry-status');
  await expect(line).toHaveText('Moved 2 of 3 to the Trash: the folder is in use.');
  await expect(page.getByRole('heading', { level: 2 }), 'the one refused is still shown').toHaveText('Preloaded recording number 2.');
  await expect(rows(page).locator('.entry-time')).toHaveText(['8:59 AM']);
  await expect(bar(page)).toHaveCount(0);
  await undo(page).click();
  await expect(rows(page)).toHaveCount(3);
  await expect(line).toHaveText('');
});

test('a delete that moves only some leaves a shown entry that moved', async ({ page }) => {
  await start(page, { library: '2', refuseMove: '20261026-085900' });
  await rows(page).first().getByRole('button').first().click();
  await toggle(page).click();
  await boxes(page).nth(0).check();
  await boxes(page).nth(1).check();
  await bar(page).getByRole('button', { name: 'Move to Trash' }).click();
  await confirmation(page).getByRole('button', { name: 'Move to Trash' }).click();
  await expect(page.getByRole('heading', { level: 2 })).toHaveCount(0);
  await expect(status(page)).toHaveText('Moved 1 of 2 to the Trash: the folder is in use.');
  await expect(undo(page)).toBeVisible();
});

test('a delete that moves none says why and stays in selection', async ({ page }) => {
  await start(page, { library: '2', refuseMove: '20261026-085900' });
  await toggle(page).click();
  await boxes(page).nth(1).check();
  await bar(page).getByRole('button', { name: 'Move to Trash' }).click();
  await confirmation(page).getByRole('button', { name: 'Move to Trash' }).click();
  await expect(page.getByRole('main').getByRole('alert')).toHaveText('Could not move the recording to the Trash: the folder is in use');
  await expect(bar(page)).toContainText('1 selected');
  await expect(undo(page)).toHaveCount(0);
});

test('deleting the shown entry with others goes back to the recorder', async ({ page }) => {
  await start(page, { library: '3' });
  await rows(page).nth(2).getByRole('button').first().click();
  await toggle(page).click();
  await boxes(page).nth(1).check();
  await boxes(page).nth(2).check();
  await bar(page).getByRole('button', { name: 'Move to Trash' }).click();
  await confirmation(page).getByRole('button', { name: 'Move to Trash' }).click();
  await expect(page.getByRole('heading', { level: 2 })).toHaveCount(0);
  await expect(status(page)).toHaveText('Moved to the Trash.');
});

test('with an entry shown, its status row offers the Undo', async ({ page }) => {
  await start(page, { library: '2' });
  await rows(page).first().getByRole('button').first().click();
  await rows(page).nth(1).getByRole('button', { name: 'Move to Trash' }).click();
  await confirmation(page).getByRole('button', { name: 'Move to Trash' }).click();
  const line = page.getByRole('main').locator('.entry-status');
  await expect(line).toHaveText('Moved to the Trash.');
  await expect(line).toHaveAttribute('title', 'Moved to the Trash.');
  await undo(page).click();
  await expect(rows(page)).toHaveCount(2);
  await expect(line).toHaveText('');
  await expect(page.getByRole('heading', { level: 2 })).toHaveText('Preloaded recording number 1.');
});

test('the Undo follows the pane: deleting the shown entry shows it in the recorder', async ({ page }) => {
  await start(page, { library: '2' });
  await rows(page).first().getByRole('button').first().click();
  await page.getByRole('main').getByRole('button', { name: 'Move to Trash' }).click();
  await confirmation(page).getByRole('button', { name: 'Move to Trash' }).click();
  await expect(status(page)).toHaveText('Moved to the Trash.');
  await undo(page).click();
  await expect(rows(page)).toHaveCount(2);
});

test('a failed Undo says why, in whichever pane is shown', async ({ page }) => {
  await start(page, { library: '3', fail: 'undoDelete' });
  await rows(page).first().getByRole('button', { name: 'Move to Trash' }).click();
  await confirmation(page).getByRole('button', { name: 'Move to Trash' }).click();
  await undo(page).click();
  await expect(page.getByRole('main').getByRole('alert')).toHaveText('Mock failure: undoDelete');
  await rows(page).first().getByRole('button').first().click();
  await rows(page).nth(1).getByRole('button', { name: 'Move to Trash' }).click();
  await confirmation(page).getByRole('button', { name: 'Move to Trash' }).click();
  await expect(page.getByRole('main').getByRole('alert'), 'a new delete clears it').toHaveCount(0);
  await undo(page).click();
  await expect(page.getByRole('main').getByRole('alert')).toHaveText('Mock failure: undoDelete');
});

test('a finish that fails says why', async ({ page }) => {
  await start(page, { library: '2', fail: 'finishDelete' });
  await rows(page).first().getByRole('button', { name: 'Move to Trash' }).click();
  await confirmation(page).getByRole('button', { name: 'Move to Trash' }).click();
  await page.clock.runFor(8_000);
  await expect(page.getByRole('main').getByRole('alert')).toHaveText('Mock failure: finishDelete');
});

test('the whole flow works from the keyboard', async ({ page }) => {
  await start(page, { library: '2' });
  await toggle(page).focus();
  await page.keyboard.press('Space');
  await expect(bar(page)).toBeVisible();
  await page.keyboard.press('Tab');
  await expect(boxes(page).first()).toBeFocused();
  await page.keyboard.press('Space');
  await page.keyboard.press('Tab');
  await expect(boxes(page).nth(1)).toBeFocused();
  await expect(bar(page)).toContainText('1 selected');
  await page.keyboard.press('Tab');
  await expect(bar(page).getByRole('button', { name: 'Move to Trash' })).toBeFocused();
  await page.keyboard.press('Enter');
  await expect(confirmation(page).getByRole('button', { name: 'Cancel' })).toBeFocused();
  await page.keyboard.press('Tab');
  await page.keyboard.press('Enter');
  await expect(rows(page)).toHaveCount(1);
  await expect(toggle(page)).toBeFocused();
  await undo(page).focus();
  await page.keyboard.press('Enter');
  await expect(rows(page)).toHaveCount(2);
});

test('every row of a long library is reachable while selecting, and the bar stays in view', async ({ page }) => {
  await page.setViewportSize({ width: 520, height: 380 });
  await start(page, { library: '40' });
  await toggle(page).click();
  await expectEveryItemReachable(rows(page));
  await boxes(page).last().check();
  await expect(bar(page)).toBeInViewport({ ratio: 1 });
  await expect(bar(page)).toContainText('1 selected');
});

test('a held delete keeps the bar waiting', async ({ page }) => {
  await start(page, { library: '2' });
  await toggle(page).click();
  await boxes(page).nth(0).check();
  await boxes(page).nth(1).check();
  await bar(page).getByRole('button', { name: 'Move to Trash' }).click();
  await hold(page, 'dictation_act');
  await confirmation(page).getByRole('button', { name: 'Move to Trash' }).click();
  await expect(bar(page).getByRole('button', { name: 'Move to Trash' })).toBeDisabled();
  await release(page, 'dictation_act');
  await expect(rows(page)).toHaveCount(0);
});

// ---- the automatic clearing ---------------------------------------------------

test('launch clears recordings older than the setting; exactly 30 days stays', async ({ page }) => {
  // 30 days after 2026-10-26 08:59:00.
  await page.clock.install({ time: Date.UTC(2026, 10, 25, 8, 59, 0) });
  await open(page, { library: '3', trashAfterDays: '30' });
  await expect(rows(page).locator('.entry-time')).toHaveText(['9:00 AM', '8:59 AM']);
  expect(await trashed(page)).toEqual(['library/20261026-085800']);
});

test('a new recording clears the old ones, and the shown entry is told to the core', async ({ page }) => {
  await page.clock.install({ time: Date.UTC(2026, 10, 25, 8, 59, 0) });
  await open(page, { library: '3', trashAfterDays: '30' });
  await rows(page).first().getByRole('button').first().click();
  await expect.poll(() => acts(page)).toEqual(['showEntry']);
  await press(page, 'New');
  await expect.poll(() => acts(page)).toEqual(['showEntry', 'new', 'showEntry']);
  await page.clock.setSystemTime(Date.UTC(2026, 10, 25, 9, 0, 1));
  await press(page, 'Record', 'Done');
  await expect(page.getByRole('textbox', { name: 'Transcript' })).toHaveValue(/^This is part 1/);
  await expect(rows(page)).toHaveCount(1);
  expect(await trashed(page)).toEqual(['library/20261026-085800', 'library/20261026-090000', 'library/20261026-085900']);
});

test('a showEntry that fails is harmless', async ({ page }) => {
  await start(page, { library: '2', trashAfterDays: '365', fail: 'showEntry' });
  await rows(page).first().getByRole('button').first().click();
  await expect(page.getByRole('heading', { level: 2 })).toHaveText('Preloaded recording number 1.');
  await expect(page.getByRole('main').getByRole('alert')).toHaveCount(0);
});

test('with the setting off the shown entry is never sent', async ({ page }) => {
  await start(page, { library: '2' });
  await rows(page).first().getByRole('button').first().click();
  await expect(page.getByRole('heading', { level: 2 })).toHaveText('Preloaded recording number 1.');
  await button(page, 'New').click();
  expect(await acts(page)).not.toContain('showEntry');
});
