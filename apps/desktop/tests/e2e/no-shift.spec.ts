import { expect, test } from './fixtures';

import { button, expectNoShift, expectSameBox, hold, nextFrame, open, press, release, status } from './helpers';

// No layout shift within a screen state (AGENTS.md). Left alone, with reasons:
// CopyButton is position: absolute and 28x28, and its check swaps one 16x16 svg
// for another. The microphone popover is position: fixed, outside main's flow,
// and its trigger name is nowrap/ellipsis. The band's .time grows into
// .band-spacer. loadError and the drawer's empty line are whole-screen or
// list-content states. The download block is the last element of main.

const SIZES = [
  { width: 760, height: 560 },
  { width: 520, height: 380 },
];
const PART_1 = 'This is part 1 of the dictation.';
const PART_2 = 'This is part 2 of the dictation.';
const FIVE = 'This IS part 1 OF the Dictation.\n\nThis is PART 2 of THE dictation.';
const ONE = PART_1.replace('dictation', 'Dictation');
const ONE_LEARNED = 'Copied to the clipboard. Learned: Dictation.';

type Page = import('@playwright/test').Page;

async function rowHeight(page: Page): Promise<void> {
  expect((await page.locator('.status-row').first().boundingBox())?.height).toBe(20);
}

async function learnOne(page: Page, params: Record<string, string> = {}): Promise<void> {
  await open(page, params);
  await press(page, 'New', 'Record', 'Done');
  await page.locator('#transcript').fill(ONE);
}

for (const colorScheme of ['light', 'dark'] as const) {
  test.describe(`${colorScheme} mode`, () => {
    test.use({ colorScheme });
    for (const size of SIZES) {
      test.describe(`${String(size.width)}x${String(size.height)}`, () => {
        test('learn one', async ({ page }) => {
          await page.setViewportSize(size);
          await learnOne(page);
          const t = page.locator('#transcript');
          const c = page.locator('.controls');
          await expectNoShift(page, t, async () => {
            await expectNoShift(page, c, async () => {
              await press(page, 'Copy');
              await expect(status(page)).toHaveText(ONE_LEARNED);
            });
          });
          await rowHeight(page);
        });

        test('learn five', async ({ page }) => {
          await page.setViewportSize(size);
          await open(page);
          await press(page, 'New', 'Record', 'Pause', 'Resume', 'Done');
          await expect(page.locator('#transcript')).toHaveValue(`${PART_1}\n\n${PART_2}`);
          await page.locator('#transcript').fill(FIVE);
          await expectNoShift(page, page.locator('#transcript'), async () => {
            await press(page, 'Copy');
            await expect(status(page)).toHaveText('Copied to the clipboard. Learned: IS, OF, Dictation, PART, THE.');
          });
          const undo = button(page, 'Undo');
          await expect(undo).toBeVisible();
          await expect(undo).toBeInViewport();
          const u = await undo.boundingBox();
          const r = await page.locator('.status-row').first().boundingBox();
          expect((u?.x ?? 0) + (u?.width ?? 0)).toBeLessThanOrEqual((r?.x ?? 0) + (r?.width ?? 0));
          expect(await status(page).evaluate((e) => e.scrollHeight <= e.clientHeight)).toBe(true);
          await rowHeight(page);
        });

        test('undo', async ({ page }) => {
          await page.setViewportSize(size);
          await learnOne(page);
          await press(page, 'Copy');
          await expect(status(page)).toHaveText(ONE_LEARNED);
          await expectNoShift(page, page.locator('#transcript'), async () => {
            await expectNoShift(page, page.locator('.status-row').first(), async () => {
              await press(page, 'Undo');
              await expect(button(page, 'Undo')).toHaveCount(0);
              await expect(status(page)).toHaveText('Copied to the clipboard.');
            });
          });
          await rowHeight(page);
        });

        test('post-processing', async ({ page }) => {
          await page.setViewportSize(size);
          await open(page, { cleanup: 'on', hold: 'cleanup' });
          await hold(page, 'transcribe');
          await press(page, 'New', 'Record', 'Done');
          await expect(status(page)).toHaveText('Transcribing the last 1 part…');
          await expectNoShift(page, page.locator('.status-row').first(), async () => {
            await expectNoShift(page, page.locator('.controls'), async () => {
              await release(page, 'transcribe');
              await expect(status(page)).toHaveText('Post-processing with local AI…');
            });
          });
          expect(await status(page).evaluate((e) => e.scrollHeight <= e.clientHeight)).toBe(true);
          await rowHeight(page);
          await release(page, 'cleanup');
          await expect(status(page)).toHaveText('Copied to the clipboard.');
        });

        test('failing copy', async ({ page }) => {
          await page.setViewportSize(size);
          await open(page, { clipboard: 'fail' });
          await press(page, 'New', 'Record', 'Done');
          const alert = page.getByRole('main').getByRole('alert');
          await expectNoShift(page, page.locator('#transcript'), async () => {
            await press(page, 'Copy');
            await expect(alert).toHaveText('Could not copy to the clipboard: pasteboard unavailable');
          });
          await expect(status(page)).toHaveClass(/visually-hidden/);
          await expect(status(page)).toHaveCSS('position', 'absolute');
          const a = await alert.boundingBox();
          const r = await page.locator('.status-row').first().boundingBox();
          expect(a?.x).toBe(r?.x);
          expect(a?.width).toBe(r?.width);
          await rowHeight(page);
        });

        test('input fallback', async ({ page }) => {
          await page.setViewportSize(size);
          const b = await page.context().newPage();
          await b.setViewportSize(size);
          await open(page, { inputDevice: 'Gone Mic' });
          await open(b);
          await press(page, 'New', 'Record');
          await press(b, 'New', 'Record');
          await expect(status(page)).toContainText('Gone Mic is not available');
          for (const sel of ['.status-row', '.controls', '.meter']) {
            await expectSameBox(page.locator(sel).first(), b.locator(sel).first());
          }
          if (size.width === 520) {
            expect(await status(page).evaluate((e) => e.scrollWidth > e.clientWidth)).toBe(true);
          }
          await rowHeight(page);
          await b.close();
        });

        test('band error', async ({ page }) => {
          await page.setViewportSize(size);
          await open(page, { fail: 'settings_set' });
          await press(page, 'New');
          const targets = [button(page, 'New'), button(page, 'Settings'), page.locator('.controls')];
          const before = [];
          for (const t of targets) before.push(await t.boundingBox());
          await page.getByRole('button', { name: /^Microphone/ }).click();
          await page.getByRole('menuitemradio', { name: 'AirPods Pro' }).click();
          await expect(page.locator('.band').getByRole('alert')).toHaveText('Mock failure: settings_set');
          for (const [i, t] of targets.entries()) expect(await t.boundingBox()).toEqual(before[i]);
          await rowHeight(page);
        });

        test('retry download', async ({ page }) => {
          await page.setViewportSize(size);
          await open(page, { model: 'fail' });
          await expect(page.getByRole('alert')).toHaveText('Could not download the speech model: the connection was reset.');
          await hold(page, 'download');
          const row = page.locator('.status-row').first();
          const controls = page.locator('.controls');
          const [b1, b2] = [await row.boundingBox(), await controls.boundingBox()];
          await press(page, 'Retry download');
          await expect(page.getByRole('alert')).toHaveCount(0);
          await expect(page.getByRole('progressbar')).toHaveAttribute('value', '0');
          expect(await row.boundingBox()).toEqual(b1);
          expect(await controls.boundingBox()).toEqual(b2);
          const d = await page.locator('.download').boundingBox();
          expect(d?.y ?? 0).toBeGreaterThanOrEqual((b2?.y ?? 0) + (b2?.height ?? 0));
          await expect(status(page)).not.toHaveClass(/visually-hidden/);
          await release(page, 'download');
          await expect(page.getByRole('progressbar')).toHaveCount(0);
          await rowHeight(page);
        });

        test('entry copy failure', async ({ page }) => {
          await page.setViewportSize(size);
          await open(page, { fail: 'library_copy', library: '1' });
          await page.locator('#library li').first().getByRole('button').first().click();
          await expectNoShift(page, page.locator('#entry-transcript'), async () => {
            await press(page, 'Copy');
            await expect(page.getByRole('main').getByRole('alert')).toHaveText('Mock failure: library_copy');
          });
          await rowHeight(page);
        });

        test('entry rename field and its refusal', async ({ page }) => {
          await page.setViewportSize(size);
          await open(page, { library: '1' });
          await page.locator('#library li').first().getByRole('button').first().click();
          await expectNoShift(page, page.locator('#entry-transcript'), async () => {
            await expectNoShift(page, page.locator('.entry-actions'), async () => {
              await page.getByRole('main').getByRole('button', { name: 'Rename' }).click();
              await expect(page.getByRole('textbox', { name: 'Name' })).toBeFocused();
            });
            await expectNoShift(page, page.getByRole('textbox', { name: 'Name' }), async () => {
              await page.getByRole('textbox', { name: 'Name' }).fill(' ');
              await page.getByRole('textbox', { name: 'Name' }).press('Enter');
              await expect(page.getByRole('main').getByRole('alert')).toHaveText('A recording needs a name.');
            });
          });
          await rowHeight(page);
        });

        test('entry audio played and moved', async ({ page }) => {
          await page.setViewportSize(size);
          await open(page, { library: '1' });
          await page.locator('#library li').first().getByRole('button').first().click();
          await expect(page.locator('.player-time')).toHaveText('0:00 / 0:03');
          await expectNoShift(page, page.locator('#entry-transcript'), async () => {
            await expectNoShift(page, page.locator('.player-position'), async () => {
              await page.getByRole('button', { name: 'Play recording' }).click();
              await expect(page.getByRole('button', { name: 'Pause recording' })).toBeVisible();
              await page.getByRole('slider', { name: 'Playback position' }).fill('2500');
              await expect(page.locator('.player-time')).toHaveText(/^0:0[23] \/ 0:03$/);
              await page.getByRole('button', { name: 'Pause recording' }).click();
              await expect(page.getByRole('button', { name: 'Play recording' })).toBeVisible();
            });
          });
          await rowHeight(page);
        });

        test('entry audio that cannot be played', async ({ page }) => {
          await page.setViewportSize(size);
          await open(page, { library: '1', audio: 'broken', hold: 'library_get' });
          await page.locator('#library li').first().getByRole('button').first().click();
          await expectNoShift(page, page.locator('.player'), async () => {
            await expect(page.getByRole('main').getByRole('alert')).toHaveText("Could not play this recording's audio.");
          });
          await rowHeight(page);
        });

        test('entry exported', async ({ page }) => {
          await page.setViewportSize(size);
          await open(page, { library: '1' });
          await page.locator('#library li').first().getByRole('button').first().click();
          await expectNoShift(page, page.locator('#entry-transcript'), async () => {
            await page.getByRole('main').getByRole('button', { name: 'Export…' }).click();
            await expect(page.locator('.entry-status')).toHaveText('Exported to Preloaded recording number 1.md.');
          });
          await rowHeight(page);
        });

        test('library search', async ({ page }) => {
          await page.setViewportSize(size);
          await open(page, { library: '12' });
          const field = page.getByRole('searchbox', { name: 'Search recordings' });
          await expectNoShift(page, field, async () => {
            await expectNoShift(page, page.locator('.library-scroll'), async () => {
              await expectNoShift(page, page.locator('#library li').first(), async () => {
                await field.fill('number 1');
                await expect(page.locator('#library li')).toHaveCount(4);
              });
              await field.fill('nowhere');
              await expect(page.locator('#library')).toContainText('No recordings match.');
              await field.press('Escape');
              await expect(page.locator('#library li')).toHaveCount(12);
            });
          });
        });

        test('settings note', async ({ page }) => {
          await page.setViewportSize(size);
          await open(page, { ollama: 'down', hold: 'ollama_models' });
          await button(page, 'Settings').click();
          await expectNoShift(page, page.getByRole('dialog'), async () => {
            await expectNoShift(page, page.locator('#summary-model'), async () => {
              await release(page, 'ollama_models');
              await expect(page.getByText('Local AI needs Ollama. Start Ollama, then reopen Settings.')).toBeVisible();
            });
          });
          expect(await page.locator('.settings .note').evaluate((e) => e.scrollWidth <= e.clientWidth)).toBe(true);
          await rowHeight(page);
        });

        test('settings save failure', async ({ page }) => {
          await page.setViewportSize(size);
          await open(page, { fail: 'settings_set' });
          await button(page, 'Settings').click();
          const dialog = page.getByRole('dialog');
          await expectNoShift(page, dialog, async () => {
            await dialog.getByRole('switch', { name: 'Enable post-processing with local AI (Ollama)' }).click();
            await expect(dialog.getByRole('alert')).toHaveText('Mock failure: settings_set');
          });
          await rowHeight(page);
        });

        test('setting the toggle shortcut', async ({ page }) => {
          await page.setViewportSize(size);
          await open(page);
          await button(page, 'Settings').click();
          const dialog = page.getByRole('dialog');
          const shortcut = dialog.getByRole('button', { name: 'Toggle dictation shortcut' });
          // The modal scrolls at this size: bring the button in first, so the
          // click does not scroll the controls below it.
          await shortcut.scrollIntoViewIfNeeded();
          await nextFrame(page);
          await expectNoShift(page, page.locator('#summary-model'), async () => {
            await expectNoShift(page, dialog.getByText('Enable post-processing with local AI (Ollama)', { exact: true }), async () => {
              await expectNoShift(page, dialog.getByText('Generate library titles with local AI (Ollama)', { exact: true }), async () => {
                await shortcut.click();
                await expect(shortcut).toHaveText('Press a shortcut…');
                await page.keyboard.press('Meta+Alt+KeyK');
                await expect(shortcut).toHaveText('⌥⌘K');
                await shortcut.click();
                await expect(shortcut).toHaveText('Press a shortcut…');
                await page.keyboard.press('Escape');
                await expect(shortcut).toHaveText('⌥⌘K');
              });
            });
          });
          await rowHeight(page);
        });

        test('the Undo after a delete, in the recorder', async ({ page }) => {
          await page.setViewportSize(size);
          await open(page, { library: '3' });
          await press(page, 'New', 'Record', 'Done');
          const t = page.locator('#transcript');
          const c = page.locator('.controls');
          await expectNoShift(page, t, async () => {
            await expectNoShift(page, c, async () => {
              await page.locator('#library li').nth(1).getByRole('button', { name: 'Move to Trash' }).click();
              await page.locator('dialog.confirm').getByRole('button', { name: 'Move to Trash' }).click();
              await expect(status(page)).toHaveText('Moved to the Trash.');
              await expect(button(page, 'Undo')).toBeVisible();
            });
          });
          await rowHeight(page);
          await expectNoShift(page, c, async () => {
            await press(page, 'Undo');
            await expect(button(page, 'Undo')).toHaveCount(0);
          });
          await rowHeight(page);
        });

        test('the Undo after a delete, beside a shown entry', async ({ page }) => {
          await page.setViewportSize(size);
          await open(page, { library: '3' });
          await page.locator('#library li').first().getByRole('button').first().click();
          const t = page.locator('#entry-transcript');
          await expect(t).toBeVisible();
          await expectNoShift(page, t, async () => {
            await page.locator('#library li').nth(1).getByRole('button', { name: 'Move to Trash' }).click();
            await page.locator('dialog.confirm').getByRole('button', { name: 'Move to Trash' }).click();
            await expect(page.locator('.entry-status')).toHaveText('Moved to the Trash.');
            await expect(button(page, 'Undo')).toBeVisible();
          });
          await rowHeight(page);
          await expectNoShift(page, t, async () => {
            await press(page, 'Undo');
            await expect(page.locator('.entry-status')).toHaveText('');
          });
        });

        test('failed undo', async ({ page }) => {
          await page.setViewportSize(size);
          await learnOne(page, { fail: 'undoLearn' });
          await press(page, 'Copy');
          await expect(status(page)).toHaveText(ONE_LEARNED);
          await expectNoShift(page, page.locator('#transcript'), async () => {
            await press(page, 'Undo');
            await expect(page.getByRole('main').getByRole('alert')).toHaveText('Mock failure: undoLearn');
          });
          await expect(button(page, 'Undo')).toBeInViewport();
          await rowHeight(page);
        });
      });
    }
  });
}
