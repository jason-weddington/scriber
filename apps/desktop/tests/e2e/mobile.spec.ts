import AxeBuilder from '@axe-core/playwright';
import type { Locator, Page } from '@playwright/test';

import { expect, test } from './fixtures';
import { button, copied, expectEveryItemReachable, expectNoShift, hold, nextFrame, open, press, release, status } from './helpers';

const PHONE = { width: 393, height: 852 };

async function expectNoViolations(page: Page): Promise<void> {
  const results = await new AxeBuilder({ page }).analyze();
  expect(results.violations.map((v) => `${v.id}: ${v.help} (${String(v.nodes.length)})`)).toEqual([]);
}

async function dockMainButtons(page: Page): Promise<Array<{ label: string; disabled: boolean; primary: boolean; icon: string | null }>> {
  return page.locator('.dock-main button').evaluateAll((els) =>
    els.map((el) => {
      const btn = el as HTMLButtonElement;
      const svg = btn.querySelector('svg[data-icon]');
      return {
        label: btn.textContent.trim(),
        disabled: btn.disabled,
        primary: btn.classList.contains('primary'),
        icon: svg?.getAttribute('data-icon') ?? null,
      };
    }),
  );
}

async function expectCenteredTimeOnlyBand(page: Page, expectTime: boolean): Promise<void> {
  const band = page.locator('.band');
  const bandBox = await band.boundingBox();
  expect(bandBox).not.toBeNull();
  expect(bandBox?.height).toBe(44);
  // No visible buttons or keyboard hints in the phone band.
  await expect(band.getByRole('button')).toHaveCount(0);
  const visibleKids = await band.evaluate((el) =>
    Array.from(el.children)
      .filter((c) => {
        const style = getComputedStyle(c);
        return style.display !== 'none' && !c.classList.contains('visually-hidden');
      })
      .map((c) => c.className),
  );
  if (expectTime) {
    expect(visibleKids).toHaveLength(1);
    expect(visibleKids[0]).toContain('time');
    const timeBox = await band.locator('.time').boundingBox();
    expect(timeBox).not.toBeNull();
    if (bandBox !== null && timeBox !== null) {
      const bandMid = bandBox.x + bandBox.width / 2;
      const timeMid = timeBox.x + timeBox.width / 2;
      expect(Math.abs(timeMid - bandMid)).toBeLessThanOrEqual(1.5);
    }
  } else {
    expect(visibleKids).toEqual([]);
  }
}

async function expectDiscardState(page: Page, visible: boolean): Promise<void> {
  const discard = page.locator('.dock-discard');
  if (visible) {
    await expect(discard).toBeVisible();
    await expect(discard).toBeEnabled();
    await expect(discard).not.toHaveClass(/\bunused\b/);
  } else {
    await expect(discard).toBeHidden();
    await expect(discard).toBeDisabled();
    await expect(discard).toHaveClass(/\bunused\b/);
    // Slot stays reserved in layout even when hidden.
    const box = await discard.boundingBox();
    expect(box).not.toBeNull();
    expect(box?.width ?? 0).toBeGreaterThan(0);
  }
}

async function expectDockGeometry(page: Page): Promise<void> {
  const dock = page.locator('.dock');
  const top = page.locator('.dock-top');
  const main = page.locator('.dock-main');
  const [dockBox, topBox, mainBox] = await Promise.all([dock.boundingBox(), top.boundingBox(), main.boundingBox()]);
  expect(dockBox).not.toBeNull();
  expect(topBox).not.toBeNull();
  expect(mainBox).not.toBeNull();
  if (dockBox === null || topBox === null || mainBox === null) throw new Error('missing dock boxes');

  // DOM order: .dock-main before .dock-top.
  const childOrder = await dock.evaluate((el) =>
    Array.from(el.children).map((c) => (c.classList.contains('dock-main') ? 'dock-main' : c.classList.contains('dock-top') ? 'dock-top' : c.className)),
  );
  expect(childOrder).toEqual(['dock-main', 'dock-top']);

  // Grid order, 12 px top padding, 36 px bottom gap at zero inset, and phase-invariant height (157 px = 1 + 12 + 60 + 48 + 36).
  await expect(dock).toHaveCSS('padding-top', '12px');
  await expect(dock).toHaveCSS('padding-bottom', '36px');
  await expect(dock).toHaveCSS('border-top-width', '1px');
  expect(dockBox.x).toBe(0);
  expect(dockBox.width).toBe(PHONE.width);
  expect(Math.round(dockBox.height)).toBe(157);
  expect(Math.round(dockBox.y + dockBox.height)).toBe(PHONE.height);
  expect(mainBox.height).toBe(60);
  expect(topBox.height).toBe(48);
  expect(Math.round(mainBox.y - dockBox.y)).toBe(13);
  expect(Math.round(topBox.y - (mainBox.y + mainBox.height))).toBe(0);
  expect(Math.round(dockBox.y + dockBox.height - (topBox.y + topBox.height))).toBe(36);
  expect(mainBox.y + mainBox.height).toBeLessThanOrEqual(topBox.y + 0.5);

  const libBox = await top.getByRole('button', { name: 'Library', exact: true }).boundingBox();
  const discardBox = await page.locator('.dock-discard').boundingBox();
  const gearBox = await top.getByRole('button', { name: 'Settings', exact: true }).boundingBox();
  expect(libBox).not.toBeNull();
  expect(discardBox).not.toBeNull();
  expect(gearBox).not.toBeNull();
  if (libBox === null || discardBox === null || gearBox === null) throw new Error('missing dock-top boxes');

  expect(libBox.width).toBeGreaterThanOrEqual(48);
  expect(libBox.height).toBeGreaterThanOrEqual(44);
  expect(gearBox.width).toBeGreaterThanOrEqual(48);
  expect(gearBox.height).toBeGreaterThanOrEqual(44);
  expect(libBox.x).toBeLessThan(discardBox.x);
  expect(discardBox.x).toBeLessThan(gearBox.x);

  const actionButtons = main.locator('button');
  const count = await actionButtons.count();
  if (count > 0) {
    const boxes = [];
    for (let i = 0; i < count; i++) {
      const btn = actionButtons.nth(i);
      const b = await btn.boundingBox();
      expect(b).not.toBeNull();
      if (b === null) throw new Error('missing dock-main button box');
      expect(b.height).toBeGreaterThanOrEqual(56);
      await expect(btn).toHaveCSS('font-size', '18px');
      boxes.push(b);
    }
    if (boxes.length === 1) {
      expect(Math.abs((boxes[0]?.width ?? 0) - (dockBox.width - 32))).toBeLessThanOrEqual(1);
    } else if (boxes.length === 2) {
      expect(Math.abs((boxes[0]?.width ?? 0) - (boxes[1]?.width ?? 0))).toBeLessThanOrEqual(1);
    }
  }

  // 156 px reservation at zero inset keeps main and .library clear of the actionable dock.
  const mainPaddingBottom = await page.locator('main').evaluate((el) => parseFloat(getComputedStyle(el).paddingBottom));
  expect(mainPaddingBottom).toBe(168);
  expect(mainPaddingBottom).toBeGreaterThanOrEqual(dockBox.height);
  const libraryBottom = await page.locator('#library').evaluate((el) => parseFloat(getComputedStyle(el).bottom));
  expect(libraryBottom).toBe(156);
  expect(PHONE.height - libraryBottom).toBeLessThanOrEqual(mainBox.y);
}

async function expectTranscriptCopyGeometry(page: Page): Promise<void> {
  const copyBtn = page.locator('.transcript-box button.copy');
  await expect(copyBtn).toHaveCount(1);
  await expect(page.getByRole('button', { name: 'Copy', exact: true })).toHaveCount(1);
  await expect(copyBtn).toBeVisible();
  await expect(copyBtn).toHaveCSS('top', '-42px');
  await expect(copyBtn).toHaveCSS('right', '-6px');
  await expect(copyBtn).toHaveCSS('width', '44px');
  await expect(copyBtn).toHaveCSS('height', '44px');

  const textarea = page.locator('.transcript-box textarea');
  await expect(textarea).toHaveCSS('padding-right', '12px');

  const label = page.locator('.transcript > label');
  const [copyBox, labelBox, taBox] = await Promise.all([
    copyBtn.boundingBox(),
    label.boundingBox(),
    textarea.boundingBox(),
  ]);
  expect(copyBox).not.toBeNull();
  expect(labelBox).not.toBeNull();
  expect(taBox).not.toBeNull();
  if (copyBox === null || labelBox === null || taBox === null) throw new Error('missing transcript copy boxes');

  const labelTextRight = await label.evaluate((el) => {
    const range = document.createRange();
    range.selectNodeContents(el);
    return range.getBoundingClientRect().right;
  });

  expect(Math.round(copyBox.width)).toBe(44);
  expect(Math.round(copyBox.height)).toBe(44);
  // Placed on the Transcript label row at its right edge, never overlapping the label text or textarea text.
  expect(copyBox.x).toBeGreaterThan(labelTextRight);
  expect(copyBox.y).toBeLessThanOrEqual(labelBox.y);
  expect(copyBox.y + copyBox.height).toBeGreaterThanOrEqual(labelBox.y + labelBox.height);
  expect(copyBox.y + copyBox.height).toBeLessThan(taBox.y + 10);
  expect(Math.abs(copyBox.x + copyBox.width - (taBox.x + taBox.width + 6))).toBeLessThanOrEqual(1);
}

test.describe('one-handed iPhone layout (393 × 852)', () => {
  test.use({ viewport: PHONE });

  test('applies phone presentation at 600 px inclusive, reflects 600/601 crossings without settings writes, and removes its matchMedia listener on unmount', async ({
    page,
  }) => {
    await page.setViewportSize({ width: 600, height: 852 });
    await open(page, { library: '3' });

    // At 600 px: phone layout active, default-open stored Library starts phone-closed.
    await expect(page.locator('.dock')).toBeVisible();
    await expect(page.locator(':root')).toHaveCSS('font-size', '16px');
    await expect(status(page)).toHaveText('Tap New to start a dictation.');
    await expect(page.locator('#library')).toBeHidden();
    await expect(page.locator('.dock').getByRole('button', { name: 'Library', exact: true })).toHaveAttribute(
      'aria-expanded',
      'false',
    );
    await expect(page.locator('.band').getByRole('button')).toHaveCount(0);
    await expect(page.locator('kbd')).toBeHidden();

    // Toggling Library on phone writes nothing to settings.
    await button(page, 'Library').click();
    await expect(page.locator('#library')).toBeVisible();
    await button(page, 'Library').click();
    await expect(page.locator('#library')).toBeHidden();
    expect(await page.evaluate(() => window.__mockBridge?.saved.length ?? -1)).toBe(0);

    // Cross to 601 px: wide layout active, persisted libraryOpen: true restored, dock removed.
    await page.setViewportSize({ width: 601, height: 852 });
    await expect(page.locator('.dock')).toHaveCount(0);
    await expect(page.locator(':root')).toHaveCSS('font-size', '14px');
    await expect(status(page)).toHaveText('Click New to start a dictation.');
    await expect(page.locator('#library')).toBeVisible();
    await expect(page.locator('.library-handle')).toBeVisible();
    await expect(page.locator('.band').getByRole('button', { name: 'Library', exact: true })).toHaveAttribute(
      'aria-expanded',
      'true',
    );

    // Cross back to 600 px: phone layout active again, Library starts phone-closed, still zero settings writes.
    await page.setViewportSize({ width: 600, height: 852 });
    await expect(page.locator('.dock')).toBeVisible();
    await expect(page.locator('#library')).toBeHidden();
    await expect(status(page)).toHaveText('Tap New to start a dictation.');
    expect(await page.evaluate(() => window.__mockBridge?.saved.length ?? -1)).toBe(0);

    // Load a library entry and verify transcript Copy switches cleanly between phone (600 px) and wide (601 px) geometry.
    await button(page, 'Library').click();
    await page.locator('#library li button').first().click();
    await expect(page.locator('#entry-transcript')).toBeVisible();
    const copyBtn = page.locator('.transcript-box button.copy');
    await expect(copyBtn).toHaveCSS('width', '44px');
    await expect(copyBtn).toHaveCSS('height', '44px');
    await expect(copyBtn).toHaveCSS('top', '-42px');
    await expect(copyBtn).toHaveCSS('right', '-6px');
    await expect(page.locator('.transcript-box textarea')).toHaveCSS('padding-right', '12px');

    await page.setViewportSize({ width: 601, height: 852 });
    await expect(page.locator('.dock')).toHaveCount(0);
    await expect(copyBtn).toHaveCSS('width', '28px');
    await expect(copyBtn).toHaveCSS('height', '28px');
    await expect(copyBtn).toHaveCSS('top', '6px');
    await expect(copyBtn).toHaveCSS('right', '18px');
    await expect(page.locator('.transcript-box textarea')).toHaveCSS('padding-right', '52px');

    await page.setViewportSize({ width: 600, height: 852 });
    await expect(page.locator('.dock')).toBeVisible();
    await expect(copyBtn).toHaveCSS('width', '44px');
    await expect(copyBtn).toHaveCSS('height', '44px');
    await expect(copyBtn).toHaveCSS('top', '-42px');
    await expect(copyBtn).toHaveCSS('right', '-6px');
    await expect(page.locator('.transcript-box textarea')).toHaveCSS('padding-right', '12px');
    expect(await page.evaluate(() => window.__mockBridge?.saved.length ?? -1)).toBe(0);

    // Verify App.svelte registers and unregisters its exact matchMedia('(max-width: 600px)') change listener on unmount.
    const cleanupResult = await page.evaluate(async () => {
      const added: Array<{ query: string; listener: EventListenerOrEventListenerObject }> = [];
      const removed: Array<{ query: string; listener: EventListenerOrEventListenerObject }> = [];
      const origMatchMedia = window.matchMedia.bind(window);
      Object.defineProperty(window, 'matchMedia', {
        configurable: true,
        value: (query: string) => {
          const mql = origMatchMedia(query);
          if (query === '(max-width: 600px)') {
            const origAdd = mql.addEventListener.bind(mql);
            const origRemove = mql.removeEventListener.bind(mql);
            mql.addEventListener = (type: string, listener: EventListenerOrEventListenerObject, opts?: boolean | AddEventListenerOptions) => {
              if (type === 'change') added.push({ query, listener });
              origAdd(type, listener, opts);
            };
            mql.removeEventListener = (type: string, listener: EventListenerOrEventListenerObject, opts?: boolean | EventListenerOptions) => {
              if (type === 'change') removed.push({ query, listener });
              origRemove(type, listener, opts);
            };
          }
          return mql;
        },
      });
      try {
        const mainSrc = await fetch('/src/main.ts').then((r) => r.text());
        const svelteMatch = /from\s+["']([^"']*\/svelte[^"']*\.js[^"']*)["']/.exec(mainSrc);
        if (svelteMatch?.[1] === undefined) throw new Error('could not locate Vite svelte module');
        const svelteMod = (await import(/* @vite-ignore */ svelteMatch[1])) as {
          mount: (component: unknown, opts: { target: HTMLElement }) => Record<string, unknown>;
          unmount: (component: Record<string, unknown>) => Promise<void>;
        };
        const appMod = (await import(/* @vite-ignore */ '/src/App.svelte')) as { default: unknown };
        const host = document.createElement('div');
        document.body.appendChild(host);
        const instance = svelteMod.mount(appMod.default, { target: host });
        await new Promise((r) => setTimeout(r, 0));
        const addedCount = added.length;
        await svelteMod.unmount(instance);
        host.remove();
        return {
          addedCount,
          removedCount: removed.length,
          sameListener: addedCount === 1 && removed.length === 1 && added[0]?.listener === removed[0]?.listener,
        };
      } finally {
        Object.defineProperty(window, 'matchMedia', { configurable: true, value: origMatchMedia });
      }
    });
    expect(cleanupResult).toEqual({ addedCount: 1, removedCount: 1, sameListener: true });
  });

  test('visible-control dictation cycle preserves dock action matrix, fixed safe-area geometry, status slot, and explicit Copy feedback', async ({
    page,
  }) => {
    await page.clock.install({ time: Date.UTC(2026, 9, 26, 12, 0, 0) });
    await open(page);

    // Verify safe-area-inset-bottom CSS declarations exist (honoring browser value including 0px).
    const safeAreaCss = await page.evaluate(() => {
      const rules: string[] = [];
      for (const sheet of Array.from(document.styleSheets)) {
        try {
          for (const rule of Array.from(sheet.cssRules)) {
            if (rule.cssText.includes('safe-area-inset-bottom')) rules.push(rule.cssText);
          }
        } catch {
          // Ignore cross-origin sheets if any.
        }
      }
      return rules.join('\n');
    });
    expect(safeAreaCss).toContain('safe-area-inset-bottom');
    expect(safeAreaCss).toContain('--dock-gap');
    expect(safeAreaCss).toContain('--dock-height');

    const dock = page.locator('.dock');
    const dockTop = page.locator('.dock-top');
    const dockDiscard = page.locator('.dock-discard');
    const statusRow = page.locator('.status-row').first();

    // Phase: idle
    await expect(status(page)).toHaveText('Tap New to start a dictation.');
    expect(await statusRow.boundingBox()).toMatchObject({ height: 48 });
    await expect(status(page)).toHaveCSS('line-height', '24px');
    await expectCenteredTimeOnlyBand(page, false);
    await expectDiscardState(page, false);
    expect(await dockMainButtons(page)).toEqual([{ label: 'New', disabled: false, primary: true, icon: 'plus' }]);
    await expectDockGeometry(page);

    // idle -> ready (New)
    await expectNoShift(page, dock, async () => {
      await expectNoShift(page, dockTop, async () => {
        await expectNoShift(page, dockDiscard, async () => {
          await expectNoShift(page, statusRow, async () => {
            await button(page, 'New').click();
            await expect(status(page)).toHaveText('Tap Record and start talking.');
          });
        });
      });
    });
    await expectCenteredTimeOnlyBand(page, true);
    await expectDiscardState(page, true);
    expect(await dockMainButtons(page)).toEqual([{ label: 'Record', disabled: false, primary: true, icon: 'microphone' }]);
    await expectDockGeometry(page);

    // ready -> recording (Record)
    await expectNoShift(page, dock, async () => {
      await expectNoShift(page, statusRow, async () => {
        await button(page, 'Record').click();
        await expect(status(page)).toContainText('Recording.');
      });
    });
    await expectCenteredTimeOnlyBand(page, true);
    await expectDiscardState(page, true);
    expect(await dockMainButtons(page)).toEqual([
      { label: 'Pause', disabled: false, primary: true, icon: 'pause' },
      { label: 'Done', disabled: false, primary: false, icon: 'check' },
    ]);
    await expectDockGeometry(page);

    // Double-click guard: detail === 2 on Pause is ignored.
    const actsBeforeDbl = await page.evaluate(() => window.__mockBridge?.acts.length ?? 0);
    await button(page, 'Pause').dispatchEvent('click', { detail: 2 });
    expect(await page.evaluate(() => window.__mockBridge?.acts.length ?? 0)).toBe(actsBeforeDbl);

    // recording -> paused (Pause)
    await expectNoShift(page, dock, async () => {
      await expectNoShift(page, statusRow, async () => {
        await button(page, 'Pause').click();
        await expect(status(page)).toContainText('Paused');
      });
    });
    await expectCenteredTimeOnlyBand(page, true);
    await expectDiscardState(page, true);
    expect(await dockMainButtons(page)).toEqual([
      { label: 'Resume', disabled: false, primary: true, icon: 'play' },
      { label: 'Done', disabled: false, primary: false, icon: 'check' },
    ]);
    await expectDockGeometry(page);

    // paused -> recording (Resume)
    await expectNoShift(page, dock, async () => {
      await expectNoShift(page, statusRow, async () => {
        await button(page, 'Resume').click();
        await expect(status(page)).toContainText('Recording.');
      });
    });

    // recording -> held transcribing (Done)
    await hold(page, 'transcribe');
    await expectNoShift(page, dock, async () => {
      await expectNoShift(page, dockDiscard, async () => {
        await expectNoShift(page, statusRow, async () => {
          await button(page, 'Done').click();
          await expect(status(page)).toContainText('Transcribing');
        });
      });
    });
    await expectCenteredTimeOnlyBand(page, true);
    await expectDiscardState(page, false);
    expect(await dockMainButtons(page)).toEqual([{ label: 'New', disabled: true, primary: true, icon: 'plus' }]);
    await expectDockGeometry(page);

    // held transcribing -> finished (release transcribe)
    await expectNoShift(page, dock, async () => {
      await expectNoShift(page, dockDiscard, async () => {
        await expectNoShift(page, statusRow, async () => {
          await release(page, 'transcribe');
          await expect(page.locator('#transcript')).toBeVisible();
        });
      });
    });
    await expectCenteredTimeOnlyBand(page, true);
    await expectDiscardState(page, true);
    expect(await dockMainButtons(page)).toEqual([{ label: 'New', disabled: false, primary: true, icon: 'plus' }]);
    await expectDockGeometry(page);
    await expectTranscriptCopyGeometry(page);

    // Done auto-copied once; editing draft and tapping transcript-box Copy appends edited text + shows check for 2 s.
    const copiedAfterDone = await copied(page);
    expect(copiedAfterDone).toHaveLength(1);
    const transcript = page.locator('#transcript');
    const transcriptCopy = page.locator('.transcript-box button.copy');
    const edited = 'This is part 1 of the Dictation.\n\nThis is part 2 of the dictation.';
    await transcript.fill(edited);

    await expectNoShift(page, statusRow, async () => {
      await expectNoShift(page, transcript, async () => {
        await expectNoShift(page, dock, async () => {
          await transcriptCopy.click();
          await expect(status(page)).toContainText('Learned: Dictation.');
        });
      });
    });
    const copiedAfterExplicit = await copied(page);
    expect(copiedAfterExplicit).toHaveLength(copiedAfterDone.length + 1);
    expect(copiedAfterExplicit.at(-1)).toBe(edited);
    await expect(transcriptCopy).toHaveClass(/\bcopied\b/);
    await expect(transcriptCopy.locator('svg[data-icon="check"]')).toBeVisible();
    expect(await dockMainButtons(page)).toEqual([{ label: 'New', disabled: false, primary: true, icon: 'plus' }]);

    // Contextual Undo action is reachable without shifting nearby content.
    const undoBtn = button(page, 'Undo');
    await expect(undoBtn).toBeVisible();
    expect((await undoBtn.boundingBox())?.height ?? 0).toBeGreaterThanOrEqual(44);
    await expectNoShift(page, statusRow, async () => {
      await expectNoShift(page, transcript, async () => {
        await undoBtn.click();
        await expect(undoBtn).toHaveCount(0);
      });
    });

    // Check icon reverts to copy after 2000 ms.
    await page.clock.runFor(2100);
    await expect(transcriptCopy).not.toHaveClass(/\bcopied\b/);
    await expect(transcriptCopy.locator('svg[data-icon="copy"]')).toBeVisible();
    expect(await dockMainButtons(page)).toEqual([{ label: 'New', disabled: false, primary: true, icon: 'plus' }]);

    // Shortened viewport (simulating the iOS keyboard open): focused textarea keeps transcript-box Copy visible and reachable.
    await page.setViewportSize({ width: 393, height: 380 });
    await transcript.focus();
    await expect(transcript).toBeFocused();
    await expect(transcriptCopy).toBeInViewport();
    const [shortCopyBox, shortDockBox] = await Promise.all([transcriptCopy.boundingBox(), dock.boundingBox()]);
    expect(shortCopyBox).not.toBeNull();
    expect(shortDockBox).not.toBeNull();
    if (shortCopyBox === null || shortDockBox === null) throw new Error('missing shortened viewport boxes');
    expect(shortCopyBox.y).toBeGreaterThanOrEqual(0);
    expect(shortCopyBox.y + shortCopyBox.height).toBeLessThanOrEqual(shortDockBox.y);
    await transcriptCopy.click();
    await expect(transcriptCopy).toHaveClass(/\bcopied\b/);
    await expect(transcriptCopy.locator('svg[data-icon="check"]')).toBeVisible();
  });

  test('Discard resets ready, recording, paused, and finished sessions cleanly', async ({ page }) => {
    await open(page);
    await press(page, 'New');
    await expectDiscardState(page, true);
    await button(page, 'Discard').click();
    await expect(status(page)).toHaveText('Tap Record and start talking.');

    await press(page, 'Record');
    await button(page, 'Discard').click();
    await expect(status(page)).toHaveText('Tap Record and start talking.');

    await press(page, 'Record', 'Pause');
    await button(page, 'Discard').click();
    await expect(status(page)).toHaveText('Tap Record and start talking.');

    await press(page, 'Record', 'Done');
    await expect(page.locator('#transcript')).toBeVisible();
    await button(page, 'Discard').click();
    await expect(status(page)).toHaveText('Tap Record and start talking.');
    expect(await dockMainButtons(page)).toEqual([{ label: 'Record', disabled: false, primary: true, icon: 'microphone' }]);
  });

  test('Retry recovers a failed transcription to finished transcript', async ({ page }) => {
    await open(page, { transcribe: 'fail' });
    await press(page, 'New', 'Record', 'Done');
    await expect(page.getByRole('main').getByRole('alert')).toContainText('could not be transcribed');
    await expectDiscardState(page, true);
    expect(await dockMainButtons(page)).toEqual([{ label: 'Retry', disabled: false, primary: true, icon: null }]);
    await expectDockGeometry(page);

    await button(page, 'Retry').click();
    await expect(page.locator('#transcript')).toHaveValue('This is part 1 of the dictation.');
    expect(await dockMainButtons(page)).toEqual([{ label: 'New', disabled: false, primary: true, icon: 'plus' }]);
    await expectTranscriptCopyGeometry(page);
  });

  test('handles model unavailability, empty draft, startup loading, and non-web load error on phone', async ({ page }) => {
    // 1. Model downloading holds Record disabled until download completes.
    await open(page, { model: 'download', hold: 'download' });
    await press(page, 'New');
    expect(await dockMainButtons(page)).toEqual([{ label: 'Record', disabled: true, primary: true, icon: 'microphone' }]);
    await expectDiscardState(page, true);
    await expect(page.getByRole('progressbar')).toBeVisible();
    await release(page, 'download');
    await expect(button(page, 'Record')).toBeEnabled();

    // 2. Model download failure shows Retry download in status-row without shifting dock/status-row.
    await open(page, { model: 'fail' });
    await press(page, 'New');
    await expect(button(page, 'Record')).toBeDisabled();
    const retryDl = button(page, 'Retry download');
    await expect(retryDl).toBeVisible();
    expect((await retryDl.boundingBox())?.height ?? 0).toBeGreaterThanOrEqual(44);
    await expectNoShift(page, page.locator('.status-row').first(), async () => {
      await expectNoShift(page, page.locator('.dock'), async () => {
        await retryDl.click();
        await expect(button(page, 'Record')).toBeEnabled();
      });
    });

    // 3. Empty draft disables transcript-box Copy (both silent mic and manual clear).
    await open(page, { mic: 'silent' });
    await press(page, 'New', 'Record', 'Done');
    await expect(status(page)).toContainText('No speech was heard.');
    expect(await dockMainButtons(page)).toEqual([{ label: 'New', disabled: false, primary: true, icon: 'plus' }]);
    await expectDiscardState(page, true);
    const silentCopy = page.locator('.transcript-box button.copy');
    await expect(silentCopy).toBeVisible();
    await expect(silentCopy).toBeDisabled();
    await page.locator('#transcript').fill('Manual text');
    await expect(silentCopy).toBeEnabled();
    await page.locator('#transcript').fill('');
    await expect(silentCopy).toBeDisabled();

    // 4. Startup loading reserves status-row and fixed dock with zero shift when snapshot arrives.
    await open(page, { hold: 'dictation_state' });
    const loadingStatus = page.locator('.status-row').first();
    expect((await loadingStatus.boundingBox())?.height).toBe(48);
    expect(await dockMainButtons(page)).toEqual([]);
    await expectNoShift(page, loadingStatus, async () => {
      await expectNoShift(page, page.locator('.dock'), async () => {
        await release(page, 'dictation_state');
        await expect(status(page)).toHaveText('Tap New to start a dictation.');
      });
    });

    // 5. Non-web load error reserves status-row, hides duplicate inline Try again, and recovers via dock Try again.
    await open(page, { fail: 'dictation_state' });
    expect((await page.locator('.status-row').first().boundingBox())?.height).toBe(48);
    await expect(page.getByRole('main').getByRole('alert')).toHaveText('Could not read the session: Mock failure: dictation_state');
    await expect(page.getByRole('button', { name: 'Try again', exact: true })).toHaveCount(1);
    await expectDiscardState(page, false);
    expect(await dockMainButtons(page)).toEqual([{ label: 'Try again', disabled: false, primary: true, icon: null }]);
    await page.evaluate(() => {
      window.__mockBridge?.setFail(null);
    });
    await button(page, 'Try again').click();
    await expect(status(page)).toHaveText('Tap New to start a dictation.');
    expect(await dockMainButtons(page)).toEqual([{ label: 'New', disabled: false, primary: true, icon: 'plus' }]);
  });

  test('Library overlay geometry, inert main, immediate close on pick, held/failed entry load, Copy and New', async ({
    page,
  }) => {
    await open(page, { library: '3' });
    const dockLib = page.locator('.dock').getByRole('button', { name: 'Library', exact: true });
    const library = page.locator('#library');
    const mainBody = page.locator('main .main-body');

    await expect(library).toBeHidden();
    await expect(dockLib).toHaveAttribute('aria-expanded', 'false');
    await expect(mainBody).not.toHaveAttribute('inert', '');

    // Open Library overlay.
    await dockLib.click();
    await expect(library).toBeVisible();
    await expect(dockLib).toHaveAttribute('aria-expanded', 'true');
    await expect(page.getByRole('separator')).toHaveCount(0);

    // Accent border & text while open.
    const accent = await page.evaluate(() => ({
      border: getComputedStyle(document.documentElement).getPropertyValue('--accent').trim(),
      ink: getComputedStyle(document.documentElement).getPropertyValue('--accent-ink').trim(),
      btnBorder: getComputedStyle(document.querySelector('.dock-top button[aria-expanded="true"]') as Element).borderTopColor,
      btnColor: getComputedStyle(document.querySelector('.dock-top button[aria-expanded="true"]') as Element).color,
    }));
    expect(accent.btnBorder).not.toBe('rgba(0, 0, 0, 0)');
    expect(accent.btnColor).toBeTruthy();

    // Fixed between band and dock, covering main, with the 156 px dock reservation keeping .library clear of the actionable dock.
    const [bandBox, dockBox, dockMainBox, libBox] = await Promise.all([
      page.locator('.band').boundingBox(),
      page.locator('.dock').boundingBox(),
      page.locator('.dock-main').boundingBox(),
      library.boundingBox(),
    ]);
    expect(bandBox).not.toBeNull();
    expect(dockBox).not.toBeNull();
    expect(dockMainBox).not.toBeNull();
    expect(libBox).not.toBeNull();
    if (bandBox === null || dockBox === null || dockMainBox === null || libBox === null)
      throw new Error('missing overlay boxes');
    expect(libBox.x).toBe(0);
    expect(libBox.width).toBe(PHONE.width);
    expect(libBox.y).toBe(bandBox.height);
    expect(Math.round(PHONE.height - (libBox.y + libBox.height))).toBe(156);
    expect(libBox.y + libBox.height).toBeLessThanOrEqual(dockMainBox.y);
    expect(Math.abs(libBox.y + libBox.height - dockBox.y)).toBeLessThanOrEqual(1);

    // Row typography and height >= 60 px.
    const firstRow = library.locator('li button').first();
    expect((await firstRow.boundingBox())?.height ?? 0).toBeGreaterThanOrEqual(60);
    await expect(firstRow.locator('.entry-summary')).toHaveCSS('font-size', '16px');
    await expect(firstRow.locator('.entry-summary')).toHaveCSS('line-height', '22px');
    await expect(firstRow.locator('.entry-time')).toHaveCSS('font-size', '12px');
    expect(await firstRow.locator('.entry-time').evaluate((el) => getComputedStyle(el).fontFamily)).toContain('Commit Mono');

    // Covered main body is inert and absent from keyboard Tab navigation.
    await expect(mainBody).toHaveAttribute('inert', '');
    await firstRow.focus();
    for (let i = 0; i < 8; i++) {
      await page.keyboard.press('Tab');
      const insideMain = await page.evaluate(() => document.activeElement?.closest('main') !== null);
      expect(insideMain).toBe(false);
    }

    // Hold library_get: pick closes overlay immediately, focuses entry heading, Copy is absent until transcript arrives.
    await hold(page, 'library_get');
    await library.locator('li button').nth(1).click();
    await expect(library).toBeHidden();
    await expect(dockLib).toHaveAttribute('aria-expanded', 'false');
    await expect(mainBody).not.toHaveAttribute('inert', '');
    await expect(page.locator('.entry-heading')).toBeFocused();
    await expectCenteredTimeOnlyBand(page, false);
    await expectDiscardState(page, false);
    expect(await dockMainButtons(page)).toEqual([{ label: 'New', disabled: false, primary: true, icon: 'plus' }]);
    await expectDockGeometry(page);
    await expect(page.locator('.transcript-box button.copy')).toHaveCount(0);

    // Release library_get -> transcript-box Copy appears on the Transcript label row; tapping copies fixture text and shows check.
    await release(page, 'library_get');
    await expect(page.locator('#entry-transcript')).toHaveValue('This is preloaded recording number 2.');
    await expectTranscriptCopyGeometry(page);
    const entryCopy = page.locator('.transcript-box button.copy');
    await expect(entryCopy).toBeEnabled();
    const beforeCopy = await copied(page);
    await entryCopy.click();
    await expect(page.locator('.entry-status')).toHaveText('Copied to the clipboard.');
    const afterCopy = await copied(page);
    expect(afterCopy).toHaveLength(beforeCopy.length + 1);
    expect(afterCopy.at(-1)).toBe('This is preloaded recording number 2.');
    await expect(entryCopy).toHaveClass(/\bcopied\b/);
    await expect(entryCopy.locator('svg[data-icon="check"]')).toBeVisible();
    expect(await dockMainButtons(page)).toEqual([{ label: 'New', disabled: false, primary: true, icon: 'plus' }]);

    // Picking a different entry resets CopyButton state (keyed by entry id).
    await dockLib.click();
    await library.locator('li button').nth(0).click();
    await expect(page.locator('#entry-transcript')).toHaveValue('This is preloaded recording number 1.');
    await expectTranscriptCopyGeometry(page);
    await expect(entryCopy).not.toHaveClass(/\bcopied\b/);
    await expect(entryCopy.locator('svg[data-icon="copy"]')).toBeVisible();
    expect(await dockMainButtons(page)).toEqual([{ label: 'New', disabled: false, primary: true, icon: 'plus' }]);

    // New returns to recorder.
    await button(page, 'New').click();
    await expect(status(page)).toHaveText('Tap Record and start talking.');
    expect(await page.evaluate(() => window.__mockBridge?.saved.length ?? -1)).toBe(0);

    // Failed entry read closes overlay, shows alert, omits transcript-box Copy, keeps sole primary New in dock.
    await open(page, { library: '2', fail: 'library_get' });
    await button(page, 'Library').click();
    await page.locator('#library li button').first().click();
    await expect(page.locator('#library')).toBeHidden();
    await expect(page.getByRole('main').getByRole('alert')).toHaveText('Mock failure: library_get');
    await expect(page.locator('.transcript-box button.copy')).toHaveCount(0);
    expect(await dockMainButtons(page)).toEqual([{ label: 'New', disabled: false, primary: true, icon: 'plus' }]);
  });

  test('Settings and Notices phone sheet geometry, EngineChoice full-card selection, cold focus, and visible-gear focus return', async ({
    page,
  }) => {
    await open(page, { hold: 'speech_models' });
    const dockGear = page.locator('.dock').getByRole('button', { name: 'Settings', exact: true });
    await dockGear.click();

    const dialog = page.locator('#settings');
    await expect(dialog).toBeVisible();
    const closeBtn = dialog.getByRole('button', { name: 'Close', exact: true });
    // Cold Settings focus falls back to Close and transfers to checked radio when catalog arrives.
    await expect(closeBtn).toBeFocused();
    await release(page, 'speech_models');
    const whisperRadio = dialog.locator('.engine[data-model="whisper-large-v3-turbo"] input[type="radio"]');
    await expect(whisperRadio).toBeChecked();
    await expect(whisperRadio).toBeFocused();

    // Bottom sheet geometry: full width, 10 px top corners, calc(100dvh - 48px) height, anchored to bottom.
    const dlgBox = await dialog.boundingBox();
    expect(dlgBox).not.toBeNull();
    if (dlgBox === null) throw new Error('missing settings sheet box');
    expect(dlgBox.x).toBe(0);
    expect(dlgBox.width).toBe(PHONE.width);
    expect(Math.round(dlgBox.height)).toBe(PHONE.height - 48);
    expect(Math.round(dlgBox.y + dlgBox.height)).toBe(PHONE.height);
    await expect(dialog).toHaveCSS('border-top-left-radius', '10px');
    await expect(dialog).toHaveCSS('border-top-right-radius', '10px');

    // Close >= 44 × 44, standard selects/inputs 16 px & >= 44 px tall, buttons >= 44 px tall.
    const closeBox = await closeBtn.boundingBox();
    expect(closeBox?.width ?? 0).toBeGreaterThanOrEqual(44);
    expect(closeBox?.height ?? 0).toBeGreaterThanOrEqual(44);

    const silenceButton = dialog.getByRole('button', { name: 'Split into parts at a pause' });
    await silenceButton.scrollIntoViewIfNeeded();
    await expect(silenceButton).toHaveCSS('font-size', '16px');
    expect((await silenceButton.boundingBox())?.height ?? 0).toBeGreaterThanOrEqual(44);
    for (const name of ['Post-processing model', 'Title model']) {
      const trigger = dialog.getByRole('button', { name });
      await trigger.scrollIntoViewIfNeeded();
      await expect(trigger).toHaveCSS('font-size', '16px');
      expect((await trigger.boundingBox())?.height ?? 0).toBeGreaterThanOrEqual(44);
    }

    const vocabInput = dialog.getByRole('textbox', { name: 'Vocabulary file', exact: true });
    await vocabInput.scrollIntoViewIfNeeded();
    await expect(vocabInput).toHaveCSS('font-size', '16px');
    expect((await vocabInput.boundingBox())?.height ?? 0).toBeGreaterThanOrEqual(44);

    // EngineChoice phone card layout & full-card selection.
    const parakeetCard = dialog.locator('.engine[data-model="parakeet-tdt-0.6b-v3"]');
    await parakeetCard.scrollIntoViewIfNeeded();
    const parakeetRadio = parakeetCard.locator('input[type="radio"]');
    const radioBox = await parakeetRadio.boundingBox();
    expect(Math.round(radioBox?.width ?? 0)).toBe(22);
    expect(Math.round(radioBox?.height ?? 0)).toBe(22);
    await expect(parakeetCard.locator('.name')).toHaveCSS('font-size', '16px');
    await expect(parakeetCard.locator('.facts dt').first()).toHaveCSS('font-size', '12px');
    await expect(parakeetCard.locator('.facts dd').first()).toHaveCSS('font-size', '12px');
    const colCount = await parakeetCard
      .locator('.facts')
      .evaluate((el) => getComputedStyle(el).gridTemplateColumns.split(' ').filter(Boolean).length);
    expect(colCount).toBe(2);

    const qwenDownload = dialog.getByRole('button', { name: /Download Qwen3-ASR 1\.7B/ });
    expect((await qwenDownload.boundingBox())?.height ?? 0).toBeGreaterThanOrEqual(36);

    // Clicking installed card body selects Parakeet at phone width.
    const lineBox = await parakeetCard.locator('.line').boundingBox();
    expect(lineBox).not.toBeNull();
    if (lineBox === null) throw new Error('missing parakeet .line box');
    await page.mouse.click(lineBox.x + lineBox.width / 2, lineBox.y + lineBox.height / 2);
    await expect(parakeetRadio).toBeChecked();
    await expect(parakeetCard).toHaveClass(/\bon\b/);

    // Notices layout: stacked name & author beside licence link with 10 px vertical padding, Back >= 44 px.
    const noticesBtn = dialog.getByRole('button', { name: 'Notices', exact: true });
    await noticesBtn.scrollIntoViewIfNeeded();
    expect((await noticesBtn.boundingBox())?.height ?? 0).toBeGreaterThanOrEqual(44);
    await noticesBtn.click();
    const backBtn = dialog.getByRole('button', { name: 'Back to settings', exact: true });
    await expect(backBtn).toBeFocused();
    expect((await backBtn.boundingBox())?.height ?? 0).toBeGreaterThanOrEqual(44);

    const firstNotice = dialog.locator('.notices li').first();
    const [whatBox, whoBox, linkBox] = await Promise.all([
      firstNotice.locator('.what').boundingBox(),
      firstNotice.locator('.who').boundingBox(),
      firstNotice.locator('a').boundingBox(),
    ]);
    expect(whatBox).not.toBeNull();
    expect(whoBox).not.toBeNull();
    expect(linkBox).not.toBeNull();
    if (whatBox === null || whoBox === null || linkBox === null) throw new Error('missing notice boxes');
    expect(whoBox.y).toBeGreaterThanOrEqual(whatBox.y + whatBox.height - 1);
    expect(linkBox.x).toBeGreaterThan(whatBox.x);
    await expect(firstNotice.locator('a')).toHaveCSS('padding-top', '10px');
    await expect(firstNotice.locator('a')).toHaveCSS('padding-bottom', '10px');

    // Dismissing from Notices restores focus to visible dock gear.
    await page.keyboard.press('Escape');
    await nextFrame(page);
    await expect(dialog).toBeHidden();
    await expect(dockGear).toBeFocused();

    // Dismissing from Settings restores focus to visible dock gear.
    await dockGear.click();
    await expect(dialog).toBeVisible();
    await closeBtn.click();
    await nextFrame(page);
    await expect(dialog).toBeHidden();
    await expect(dockGear).toBeFocused();

    // Resizing from phone to wide while Settings is open restores focus to the band gear visible at dismissal.
    await dockGear.click();
    await expect(dialog).toBeVisible();
    await page.setViewportSize({ width: 601, height: 852 });
    await page.keyboard.press('Escape');
    await nextFrame(page);
    await expect(page.locator('.band').getByRole('button', { name: 'Settings', exact: true })).toBeFocused();
  });

  test('overflowing Library (?library=30) and short-height Settings controls are every-item reachable', async ({ page }) => {
    await open(page, { library: '30' });
    await button(page, 'Library').click();
    const scrollContainer = page.locator('#library .library-scroll');
    await expect(scrollContainer).toBeVisible();
    await expectEveryItemReachable(page.locator('#library li button'), {
      minItems: 30,
      container: scrollContainer,
      checkAll: true,
    });
    expect(await page.evaluate(() => document.documentElement.scrollHeight <= window.innerHeight)).toBe(true);

    // Short-height Settings sheet focusable controls reachability.
    await page.setViewportSize({ width: 393, height: 360 });
    await button(page, 'Settings').click();
    const settingsBody = page.locator('#settings .settings-body');
    await expect(settingsBody).toBeVisible();
    const controls: Locator = settingsBody.locator('input:not([disabled]), button:not([disabled])');
    await expectEveryItemReachable(controls, {
      minItems: 4,
      container: settingsBody,
      checkAll: true,
    });
  });

  test('phone dropdown touch targets (>= 44 px) and overflowing option list reachability', async ({ page }) => {
    await open(page, { manyModels: '1' });
    await button(page, 'Settings').click();
    const dialog = page.locator('#settings');
    await expect(dialog).toBeVisible();

    const trigger = dialog.getByRole('button', { name: 'Post-processing model' });
    await expect(trigger).toBeEnabled();
    await trigger.scrollIntoViewIfNeeded();
    await expect(trigger).toHaveCSS('font-size', '16px');
    expect((await trigger.boundingBox())?.height ?? 0).toBeGreaterThanOrEqual(44);

    await trigger.click();
    const search = dialog.getByRole('searchbox', { name: 'Search models' });
    await expect(search).toBeVisible();
    await expect(search).toHaveCSS('font-size', '16px');
    expect((await search.boundingBox())?.height ?? 0).toBeGreaterThanOrEqual(44);

    const listbox = dialog.getByRole('listbox', { name: 'Post-processing model' });
    const options = listbox.getByRole('option');
    await expect(options).toHaveCount(12);
    await expect(options.first()).toHaveCSS('font-size', '16px');
    const heights = await options.evaluateAll((els) => els.map((el) => el.getBoundingClientRect().height));
    expect(heights.every((h) => h >= 44), `expected every phone option >= 44 px, got ${JSON.stringify(heights)}`).toBe(true);

    await expectEveryItemReachable(options, {
      minItems: 12,
      container: listbox,
      checkAll: true,
    });

    // Also verify touch target sizes at the exact 600 px mobile breakpoint.
    await page.keyboard.press('Escape');
    await page.setViewportSize({ width: 600, height: 852 });
    await trigger.scrollIntoViewIfNeeded();
    expect((await trigger.boundingBox())?.height ?? 0).toBeGreaterThanOrEqual(44);
    await trigger.click();
    expect((await search.boundingBox())?.height ?? 0).toBeGreaterThanOrEqual(44);
    expect((await options.first().boundingBox())?.height ?? 0).toBeGreaterThanOrEqual(44);
  });

  for (const colorScheme of ['light', 'dark'] as const) {
    test.describe(`axe checks (${colorScheme})`, () => {
      test.use({ colorScheme, viewport: PHONE });

      test('passes axe in idle, empty Library, ready, recording, paused, transcribing, finished, and copied', async ({
        page,
      }) => {
        await open(page);
        await expect(status(page)).toHaveText('Tap New to start a dictation.');
        await expectNoViolations(page);

        // Empty Library overlay
        await button(page, 'Library').click();
        await expect(page.locator('#library .empty')).toBeVisible();
        await expectNoViolations(page);
        await button(page, 'Library').click();

        // Ready
        await press(page, 'New');
        await expect(status(page)).toHaveText('Tap Record and start talking.');
        await expectNoViolations(page);

        // Recording
        await press(page, 'Record');
        await expect(status(page)).toContainText('Recording.');
        await expectNoViolations(page);

        // Paused
        await press(page, 'Pause');
        await expect(status(page)).toContainText('Paused');
        await expectNoViolations(page);

        // Transcribing (held)
        await hold(page, 'transcribe');
        await press(page, 'Resume', 'Done');
        await expect(status(page)).toContainText('Transcribing');
        await expectNoViolations(page);

        // Finished
        await release(page, 'transcribe');
        await expect(page.locator('#transcript')).toBeVisible();
        await expectNoViolations(page);

        // Finished, just copied (transcript-box Copy check state)
        await page.locator('.transcript-box button.copy').click();
        await expect(page.locator('.transcript-box button.copy.copied')).toBeVisible();
        await expectNoViolations(page);
      });

      test('passes axe in failed, populated Library, selected entry, non-web load error, Settings, and Notices', async ({
        page,
      }) => {
        // Failed
        await open(page, { transcribe: 'fail' });
        await press(page, 'New', 'Record', 'Done');
        await expect(button(page, 'Retry')).toBeVisible();
        await expectNoViolations(page);

        // Populated Library + selected entry
        await open(page, { library: '6' });
        await button(page, 'Library').click();
        await expect(page.locator('#library li')).toHaveCount(6);
        await expectNoViolations(page);
        await page.locator('#library li button').first().click();
        await expect(page.locator('#entry-transcript')).toBeVisible();
        await expectNoViolations(page);

        // Settings + Notices
        await button(page, 'Settings').click();
        await expect(page.locator('#settings[open]')).toBeVisible();
        await expectNoViolations(page);
        await page.locator('#settings').getByRole('button', { name: 'Notices', exact: true }).click();
        await expect(page.locator('#settings .notices li')).toHaveCount(7);
        await expectNoViolations(page);
        await page.keyboard.press('Escape');
        await nextFrame(page);

        // Non-web load error
        await open(page, { fail: 'dictation_state' });
        await expect(page.getByRole('main').getByRole('alert')).toBeVisible();
        await expectNoViolations(page);
      });
    });
  }
});
