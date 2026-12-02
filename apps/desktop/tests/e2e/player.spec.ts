import type { Page } from '@playwright/test';

import { expect, test } from './fixtures';

import { button, expectNoShift, open, press } from './helpers';

// The shown entry's player: Play / Pause, a seekable position, elapsed /
// total. The mock answers each entry's audio as MOCK_AUDIO_MS (3 s) of a
// quiet tone in a WAV data URL (src/lib/mock.ts), so Chromium really plays
// it; the tests read the <audio> element's paused and currentTime, not sound.
// Playing stops and rewinds when another entry is shown, on New, when the
// entry goes to the Trash and when the window starts recording.

function rows(page: Page) {
  return page.locator('#library li');
}

async function show(page: Page, n: number): Promise<void> {
  await rows(page).nth(n).getByRole('button').first().click();
  await expect(page.getByRole('textbox', { name: 'Transcript' })).toBeVisible();
}

function play(page: Page) {
  return button(page, 'Play recording');
}

function pause(page: Page) {
  return button(page, 'Pause recording');
}

function position(page: Page) {
  return page.getByRole('slider', { name: 'Playback position' });
}

function time(page: Page) {
  return page.locator('.player-time');
}

/** Every <audio> element on the page: whether it is paused, and where it is, in seconds. */
async function audios(page: Page): Promise<{ paused: boolean; at: number }[]> {
  return page.locator('audio').evaluateAll((els) => els.map((e) => ({ paused: (e as HTMLAudioElement).paused, at: (e as HTMLAudioElement).currentTime })));
}

/** Waits until the one <audio> element is playing and has moved on from the start. */
async function expectPlaying(page: Page): Promise<void> {
  await expect(pause(page)).toBeVisible();
  await expect.poll(async () => (await audios(page))[0]?.at ?? 0).toBeGreaterThan(0);
  expect((await audios(page)).map((a) => a.paused)).toEqual([false]);
}

/** Shows entry `n` and waits for its audio's length to be known. */
async function ready(page: Page, n = 0): Promise<void> {
  await show(page, n);
  await expect(time(page)).toHaveText('0:00 / 0:03');
  await expect(play(page)).toBeEnabled();
}

test('Play plays the recording and Pause pauses it where it is', async ({ page }) => {
  await open(page, { library: '2' });
  await ready(page);
  await expect(position(page)).toBeEnabled();
  await expect(position(page)).toHaveAttribute('aria-valuetext', '0:00 / 0:03');
  await play(page).click();
  await expectPlaying(page);
  await pause(page).click();
  await expect(play(page)).toBeVisible();
  const [stopped] = await audios(page);
  expect(stopped?.paused).toBe(true);
  expect(stopped?.at ?? 0).toBeGreaterThan(0);
});

test('playing to the end leaves it paused at the end', async ({ page }) => {
  await open(page, { library: '1' });
  await ready(page);
  await position(page).fill('2900');
  await play(page).click();
  await expect(play(page)).toBeVisible({ timeout: 5000 });
  await expect(time(page)).toHaveText('0:03 / 0:03');
  expect((await audios(page)).map((a) => a.paused)).toEqual([true]);
});

test('the slider seeks, by value and by the arrow keys', async ({ page }) => {
  await open(page, { library: '1' });
  await ready(page);
  await position(page).fill('1500');
  await expect(time(page)).toHaveText('0:01 / 0:03');
  await expect(position(page)).toHaveAttribute('aria-valuetext', '0:01 / 0:03');
  await expect.poll(async () => (await audios(page))[0]?.at).toBeCloseTo(1.5, 1);
  await position(page).fill('2500');
  await expect(time(page)).toHaveText('0:02 / 0:03');
  await position(page).fill('0');
  await position(page).press('End');
  await expect(time(page)).toHaveText('0:03 / 0:03');
  await expect.poll(async () => (await audios(page))[0]?.at).toBeCloseTo(3, 1);
});

test('Space plays and pauses with the focus on the player, and nowhere else', async ({ page }) => {
  await open(page, { library: '1' });
  await ready(page);
  // The slider: Space is the player's, once per press however long it is held.
  await position(page).focus();
  await page.keyboard.down(' ');
  await page.keyboard.down(' ');
  await page.keyboard.up(' ');
  await expectPlaying(page);
  await position(page).press(' ');
  await expect(play(page)).toBeVisible();
  // The button: its own Space, exactly once.
  await play(page).focus();
  await page.keyboard.press(' ');
  await expectPlaying(page);
  await pause(page).press(' ');
  await expect(play(page)).toBeVisible();
  expect((await audios(page)).map((a) => a.paused)).toEqual([true]);
  // Elsewhere in the entry, Space plays nothing and acts on nothing.
  await page.getByRole('textbox', { name: 'Transcript' }).focus();
  const acts = await page.evaluate(() => window.__mockBridge?.acts.length);
  await page.keyboard.press(' ');
  await page.getByRole('main').getByRole('heading', { level: 2 }).click();
  await page.keyboard.press(' ');
  await expect(play(page)).toBeVisible();
  expect((await audios(page)).map((a) => a.paused)).toEqual([true]);
  expect(await page.evaluate(() => window.__mockBridge?.acts.length)).toBe(acts);
});

test('showing another entry stops and rewinds the player', async ({ page }) => {
  await open(page, { library: '2' });
  await ready(page, 0);
  await play(page).click();
  await expectPlaying(page);
  await ready(page, 1);
  expect(await audios(page)).toEqual([{ paused: true, at: 0 }]);
});

test('New stops the player', async ({ page }) => {
  await open(page, { library: '1' });
  await ready(page);
  await play(page).click();
  await expectPlaying(page);
  await page.keyboard.press('Meta+n');
  await expect(play(page)).toHaveCount(0);
  expect(await audios(page)).toEqual([]);
  await show(page, 0);
  await expect(time(page)).toHaveText('0:00 / 0:03');
  expect(await audios(page)).toEqual([{ paused: true, at: 0 }]);
});

test('moving the entry to the Trash stops the player', async ({ page }) => {
  await open(page, { library: '2' });
  await ready(page);
  await play(page).click();
  await expectPlaying(page);
  await page.getByRole('main').getByRole('button', { name: 'Move to Trash' }).click();
  await page.getByRole('dialog').getByRole('button', { name: 'Move to Trash' }).click();
  await expect(rows(page)).toHaveCount(1);
  expect(await audios(page)).toEqual([]);
});

test('recording stops, rewinds and disables the player until it ends', async ({ page }) => {
  await open(page, { library: '1' });
  await ready(page);
  await position(page).fill('1500');
  await play(page).click();
  await expectPlaying(page);
  await page.evaluate(() => window.__mockBridge?.menuRecord());
  await expect(play(page)).toBeDisabled();
  await expect(position(page)).toBeDisabled();
  expect(await audios(page)).toEqual([{ paused: true, at: 0 }]);
  await expect(time(page)).toHaveText('0:00 / 0:03');
  // Back on the recorder, Done; the entry plays again.
  await page.keyboard.press('Meta+n');
  await press(page, 'Done');
  await expect(page.getByRole('textbox', { name: 'Transcript' })).toBeVisible();
  await show(page, 1);
  await expect(play(page)).toBeEnabled();
});

test('an entry that kept no audio shows the player disabled, saying why', async ({ page }) => {
  await open(page, { library: '1', audio: 'none' });
  await show(page, 0);
  await expect(play(page)).toBeDisabled();
  await expect(play(page)).toHaveAttribute('title', 'No audio was kept for this recording');
  await expect(page.locator('.player')).toHaveAttribute('title', 'No audio was kept for this recording');
  await expect(position(page)).toBeDisabled();
  await expect(time(page)).toHaveText('0:00 / 0:00');
  expect(await page.locator('audio').getAttribute('src')).toBeNull();
});

test('audio that cannot be played says so in the status row', async ({ page }) => {
  await open(page, { library: '1', audio: 'broken' });
  await show(page, 0);
  await expect(page.getByRole('main').getByRole('alert')).toHaveText("Could not play this recording's audio.");
  await expect(play(page)).toBeDisabled();
  await expect(play(page)).not.toHaveAttribute('title');
});

test('when the audio cannot be found, the status row says why', async ({ page }) => {
  await open(page, { library: '1', fail: 'library_audio' });
  await show(page, 0);
  await expect(page.getByRole('main').getByRole('alert')).toHaveText('Mock failure: library_audio');
  await expect(play(page)).toBeDisabled();
});

test('playing and seeking move nothing else in the entry', async ({ page }) => {
  await open(page, { library: '1' });
  await ready(page);
  for (const fixed of ['#entry-transcript', '.entry-actions', '.player-position', '.player-time']) {
    await expectNoShift(page, page.locator(fixed), async () => {
      await play(page).click();
      await expectPlaying(page);
      await position(page).fill('2000');
      await expect(time(page)).toHaveText(/^0:0[23] \/ 0:03$/);
      await pause(page).click();
      await expect(play(page)).toBeVisible();
      await position(page).fill('0');
    });
  }
});
