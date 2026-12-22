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
  { width: 620, height: 380 },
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
          await open(page, { cleanup: 'on', cleanupModel: 'gemma3:4b', hold: 'cleanup' });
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
          if (size.width === 620) {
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
          await page.locator('#library li').first().getByRole('button').click();
          await expectNoShift(page, page.locator('#entry-transcript'), async () => {
            await press(page, 'Copy');
            await expect(page.getByRole('main').getByRole('alert')).toHaveText('Mock failure: library_copy');
          });
          await rowHeight(page);
        });

        test('settings note', async ({ page }) => {
          await page.setViewportSize(size);
          await open(page, { ollama: 'down', hold: 'ollama_models' });
          await button(page, 'Settings').click();
          const about = page.locator('#settings .about');
          await about.scrollIntoViewIfNeeded();
          await nextFrame(page);
          await expectNoShift(page, page.getByRole('dialog'), async () => {
            await expectNoShift(page, page.locator('#cleanup-model'), async () => {
              await expectNoShift(page, page.locator('#summary-model'), async () => {
                await expectNoShift(page, about, async () => {
                  await release(page, 'ollama_models');
                  await expect(page.getByText('Local AI needs Ollama. Install or start Ollama, then reopen Settings.')).toBeVisible();
                });
              });
            });
          });
          expect(await page.locator('.settings .note').evaluate((e) => e.scrollWidth <= e.clientWidth)).toBe(true);
          await rowHeight(page);
        });

        test('settings settled populated vs Ollama unavailable keep identical control positions', async ({ page }) => {
          await page.setViewportSize(size);
          const downPage = await page.context().newPage();
          await downPage.setViewportSize(size);
          try {
            await open(page);
            await open(downPage, { ollama: 'down' });
            await button(page, 'Settings').click();
            await button(downPage, 'Settings').click();
            await expect(page.locator('#summary-model')).toBeEnabled();
            await expect(downPage.getByText('Local AI needs Ollama. Install or start Ollama, then reopen Settings.')).toBeVisible();
            for (const p of [page, downPage]) {
              await p.locator('#settings .settings-body').evaluate((el) => {
                el.scrollTop = el.scrollHeight;
              });
              await nextFrame(p);
            }
            for (const sel of [
              '#cleanup-model',
              '#summary-model',
              '#settings .status-row',
              '#settings .about',
            ]) {
              await expectSameBox(page.locator(sel), downPage.locator(sel));
            }
            for (const switchName of [
              'Enable post-processing with local AI (Ollama)',
              'Generate library titles with local AI (Ollama)',
            ]) {
              await expectSameBox(
                page.getByRole('switch', { name: switchName }),
                downPage.getByRole('switch', { name: switchName }),
              );
            }
          } finally {
            await downPage.close();
          }
        });

        test('settings save failure', async ({ page }) => {
          await page.setViewportSize(size);
          await open(page, { fail: 'settings_set' });
          await button(page, 'Settings').click();
          const dialog = page.getByRole('dialog');
          const toggle = dialog.getByRole('switch', { name: 'Enable post-processing with local AI (Ollama)' });
          const about = dialog.locator('.about');
          // Bring the toggle into view first so clicking it does not scroll the modal body.
          await toggle.scrollIntoViewIfNeeded();
          await nextFrame(page);
          await expectNoShift(page, dialog, async () => {
            await expectNoShift(page, page.locator('#summary-model'), async () => {
              await expectNoShift(page, about, async () => {
                await toggle.click();
                await expect(dialog.getByRole('alert')).toHaveText('Mock failure: settings_set');
              });
            });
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

        test('settings dropdown popover', async ({ page }) => {
          await page.setViewportSize(size);
          await open(page, { manyModels: '1' });
          await button(page, 'Settings').click();
          const dialog = page.getByRole('dialog', { name: 'Settings' });
          const cleanupTrigger = dialog.locator('#cleanup-model');
          const summaryTrigger = dialog.locator('#summary-model');
          const settingsStatusRow = dialog.locator('.status-row');
          await expect(cleanupTrigger).toBeEnabled();
          // Bring the trigger into view first so clicking it does not scroll the modal body.
          await cleanupTrigger.scrollIntoViewIfNeeded();
          await nextFrame(page);
          await expectNoShift(page, dialog, async () => {
            await expectNoShift(page, cleanupTrigger, async () => {
              await expectNoShift(page, summaryTrigger, async () => {
                await expectNoShift(page, settingsStatusRow, async () => {
                  await cleanupTrigger.click();
                  await expect(dialog.getByRole('listbox', { name: 'Post-processing model' })).toBeVisible();
                });
              });
            });
          });
          await expectNoShift(page, dialog, async () => {
            await expectNoShift(page, cleanupTrigger, async () => {
              await expectNoShift(page, summaryTrigger, async () => {
                await expectNoShift(page, settingsStatusRow, async () => {
                  await page.keyboard.press('Escape');
                  await expect(dialog.getByRole('listbox', { name: 'Post-processing model' })).toHaveCount(0);
                });
              });
            });
          });
          await rowHeight(page);
        });

        test('reset to defaults', async ({ page }) => {
          await page.setViewportSize(size);
          await open(page);
          await button(page, 'Settings').click();
          const dialog = page.locator('#settings');
          const about = dialog.locator('.about');
          const version = about.locator('.version');
          const reset = about.locator('.reset');
          const notices = about.getByRole('button', { name: 'Notices', exact: true });
          const confirmation = page.getByRole('dialog', { name: 'Reset settings to defaults?' });
          const confirm = confirmation.getByRole('button', { name: 'Reset', exact: true });
          await reset.scrollIntoViewIfNeeded();
          await nextFrame(page);
          /** The About row's three boxes are the same after `action`. */
          const still = (action: () => Promise<void>) =>
            expectNoShift(page, version, () => expectNoShift(page, reset, () => expectNoShift(page, notices, action)));
          await still(async () => {
            await reset.click();
            await expect(confirmation).toBeVisible();
          });
          await expectNoShift(page, confirmation, async () => {
            await page.evaluate(() => window.__mockBridge?.setFail('settings_reset'));
            await hold(page, 'settings_reset');
            await still(async () => {
              await confirm.click();
              await expect(confirm).toBeDisabled();
            });
          });
          await expectNoShift(page, confirmation, async () => {
            await release(page, 'settings_reset');
            await expect(confirmation.getByRole('alert')).toHaveText('Mock failure: settings_reset');
          });
          await page.evaluate(() => window.__mockBridge?.setFail(null));
          await still(async () => {
            await confirm.click();
            await expect(about.getByRole('status')).toHaveText('Reset');
          });
          await still(async () => {
            await expect(about.getByRole('status')).toHaveText('', { timeout: 4000 });
          });
        });

        test('settings and notices', async ({ page }) => {
          await page.setViewportSize(size);
          await open(page);
          await button(page, 'Settings').click();
          const dialog = page.locator('#settings');
          const notices = dialog.getByRole('button', { name: 'Notices', exact: true });
          const originalBox = await dialog.boundingBox();
          await notices.click();
          await expect(dialog.getByRole('heading', { level: 3, name: 'Notices' })).toBeVisible();
          await dialog.getByRole('button', { name: 'Back to settings', exact: true }).click();
          await expect(notices).toBeFocused();
          expect(await dialog.boundingBox()).toEqual(originalBox);
          await rowHeight(page);
        });

        test('speech model download-to-progress and progress-to-installed', async ({ page }) => {
          await page.setViewportSize(size);
          await open(page);
          await button(page, 'Settings').click();
          const dialog = page.getByRole('dialog', { name: 'Settings' });
          const qwenCard = dialog.locator('.engine[data-model="qwen3-asr-1.7b"]');
          const whisperCard = dialog.locator('.engine[data-model="whisper-large-v3-turbo"]');
          const dlBtn = qwenCard.getByRole('button', { name: /Download Qwen3-ASR 1\.7B/ });
          await expect(dlBtn).toBeVisible();
          await qwenCard.scrollIntoViewIfNeeded();
          await nextFrame(page);
          await hold(page, 'download');
          await expectNoShift(page, qwenCard, async () => {
            await expectNoShift(page, whisperCard, async () => {
              await dlBtn.click();
              await expect(qwenCard.getByRole('progressbar', { name: 'Downloading Qwen3-ASR 1.7B' })).toBeVisible();
            });
          });
          await expectNoShift(page, qwenCard, async () => {
            await expectNoShift(page, whisperCard, async () => {
              await release(page, 'download');
              await expect(qwenCard.getByRole('radio')).toBeChecked();
            });
          });
          await rowHeight(page);
        });

        test('speech model busy and catalog failure status feedback', async ({ page }) => {
          await page.setViewportSize(size);
          await open(page);
          await button(page, 'Settings').click();
          const dialog = page.getByRole('dialog', { name: 'Settings' });
          const about = dialog.locator('.about');
          await about.scrollIntoViewIfNeeded();
          await nextFrame(page);
          await page.evaluate(() => {
            window.__mockBridge?.setSpeechBusy(true);
          });
          await expectNoShift(page, dialog, async () => {
            await expectNoShift(page, page.locator('#summary-model'), async () => {
              await expectNoShift(page, about, async () => {
                await dialog
                  .locator('.engine[data-model="parakeet-tdt-0.6b-v3"] input[type="radio"]')
                  .evaluate((el) => {
                    (el as HTMLInputElement).click();
                  });
                await expect(dialog.getByRole('alert')).toHaveText('The speech model is busy.');
              });
            });
          });
          await rowHeight(page);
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

    for (const size of [
      { width: 390, height: 844 },
      { width: 960, height: 640 },
      { width: 1024, height: 768 },
      { width: 1440, height: 900 },
    ]) {
      test(`Settings at ${size.width} × ${size.height} keeps identical control positions and two unclipped Ollama note lines`, async ({
        page,
      }) => {
        await page.setViewportSize(size);
        const downPage = await page.context().newPage();
        await downPage.setViewportSize(size);
        try {
          await open(page);
          await open(downPage, { ollama: 'down' });
          await button(page, 'Settings').click();
          await button(downPage, 'Settings').click();
          await expect(page.locator('#summary-model')).toBeEnabled();
          const note = downPage.getByText('Local AI needs Ollama. Install or start Ollama, then reopen Settings.');
          await expect(note).toBeVisible();
          for (const p of [page, downPage]) {
            await p.locator('#settings .settings-body').evaluate((el) => {
              el.scrollTop = el.scrollHeight;
            });
            await nextFrame(p);
          }
          for (const sel of ['#cleanup-model', '#summary-model', '#settings .status-row', '#settings .about']) {
            await expectSameBox(page.locator(sel), downPage.locator(sel));
          }
          if (size.width > 600) {
            await expect(downPage.locator('#settings .settings-cols')).toHaveCSS('display', 'grid');
            await expect(downPage.locator('#settings .settings-cols .status-row')).toHaveCSS('height', '40px');
          }
          const noteMetrics = await downPage.locator('#settings .note').evaluate((el) => {
            const style = getComputedStyle(el);
            const lineHeight = parseFloat(style.lineHeight);
            return {
              unclippedY: el.scrollHeight <= el.clientHeight,
              unclippedX: el.scrollWidth <= el.clientWidth,
              lines: Math.round(el.scrollHeight / lineHeight),
            };
          });
          expect(noteMetrics).toEqual({ unclippedY: true, unclippedX: true, lines: 2 });
        } finally {
          await downPage.close();
        }
      });
    }
  });
}
