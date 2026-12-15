import { join } from 'node:path';
import type { Page } from '@playwright/test';

import { expect, test } from './fixtures';
import { button, expectEveryItemReachable, expectNoShift, hold, nextFrame, open, press, release } from './helpers';
import {
  BLOCKERS, CHECK, DAILY, DAY, DOWNLOAD, INSTALL, NOTES, NOW, OFFER, RUNNING, STATES,
  closeSettings, installSnapshotFrames, openSettings, pushSnapshot, scrollToUpdates, settings,
  snapshotFor, startUpdates, updateStatus, visitUpdateState,
} from './update-helpers';

const effects = (page: Page) => page.evaluate(() => window.__mockBridge?.updaterEffects);
const daily = (page: Page) => settings(page).getByRole('switch', { name: DAILY });
const facts = (page: Page) => settings(page).locator('.update-facts dd');
const action = (page: Page) => settings(page).locator('.update-action');
const notesSlot = (page: Page) => settings(page).locator('.update-actions .quiet');

async function makeOffer(page: Page, releaseNotes = OFFER.releaseNotes) {
  await page.evaluate((offer) => window.__mockBridge?.updaterSetCheckOutcome({ kind: 'available', offer }), { ...OFFER, releaseNotes });
  await press(page, CHECK);
  await expect(button(page, DOWNLOAD)).toBeEnabled();
}

test('unconfigured builds display only the version and disable the controls', async ({ page }) => {
  await open(page);
  await openSettings(page);
  await expect(facts(page)).toHaveText(['0.0.0-mock', 'None', 'Never']);
  await expect(action(page)).toBeDisabled();
  await expect(daily(page)).toBeDisabled();
  await expect(daily(page)).not.toBeChecked();
  await expect(notesSlot(page)).toBeDisabled();
  expect(await effects(page)).toEqual([]);
});

test('the daily opt-in persists across reopen and a refused write rolls back', async ({ page }) => {
  await startUpdates(page);
  await expect(daily(page)).not.toBeChecked();
  await daily(page).check();
  await expect.poll(() => effects(page)).toEqual(['optIn:on', 'check:timer']);
  await closeSettings(page);
  await openSettings(page);
  await expect(daily(page)).toBeChecked();
  await page.evaluate(() => window.__mockBridge?.setFail('settings_set'));
  await daily(page).click();
  await expect(settings(page).locator('.status-row [role="alert"]')).toBeVisible();
  await expect(daily(page)).toBeChecked();
  expect(await effects(page)).toEqual(['optIn:on', 'check:timer']);
  await closeSettings(page);
  await openSettings(page);
  await expect(daily(page)).toBeChecked();
});

test('wake and foreground catch up once when due and an offer stays in Settings', async ({ page }) => {
  await startUpdates(page);
  await page.evaluate(() => {
    window.__mockBridge?.updaterTrigger('wake');
    window.__mockBridge?.updaterTrigger('foreground');
  });
  expect(await effects(page)).toEqual([]);
  await daily(page).check();
  await expect(updateStatus(page)).toHaveText('Scriber is up to date.');
  await closeSettings(page);
  await hold(page, 'updater_check');
  await page.evaluate(({ offer, due }) => {
    const mock = window.__mockBridge;
    if (!mock) throw new Error('Mock bridge unavailable');
    mock.updaterSetCheckOutcome({ kind: 'available', offer });
    mock.updaterTrigger('wake', due);
    mock.updaterTrigger('foreground', due);
  }, { offer: OFFER, due: NOW + DAY });
  expect(await effects(page)).toEqual(['optIn:on', 'check:timer', 'check:wake']);
  await release(page, 'updater_check');
  await nextFrame(page);
  await expect(page.getByRole('heading', { name: 'Updates', exact: true })).toHaveCount(0);
  await expect(page.getByText('Scriber 0.21.0 (build 31) is available.')).toHaveCount(0);
  await expect(page.getByRole('button', { name: DOWNLOAD, exact: true })).toHaveCount(0);
  await openSettings(page);
  await expect(updateStatus(page)).toHaveText('Scriber 0.21.0 (build 31) is available.');
});

test('manual checks with daily checks off distinguish success and both check failures', async ({ page }) => {
  await startUpdates(page);
  await expect(facts(page)).toHaveText(['0.20.0 (build 30)', 'Stable', 'Never']);
  await hold(page, 'updater_check');
  await press(page, CHECK);
  await expect(action(page)).toHaveAttribute('aria-busy', 'true');
  await expect(updateStatus(page)).toHaveText('Checking for updates…');
  await release(page, 'updater_check');
  await expect(updateStatus(page)).toHaveText('Scriber is up to date.');
  await expect(facts(page).last()).toHaveText('Just now');
  await page.clock.setFixedTime((NOW + 2 * DAY) * 1000);
  for (const privateFeed of [false, true]) {
    await page.evaluate((eligible) => window.__mockBridge?.updaterSetCheckOutcome({ kind: 'error', localNetworkHintEligible: eligible }), privateFeed);
    await hold(page, 'updater_check');
    await press(page, CHECK);
    await expect(facts(page).last()).toHaveText('2 days ago');
    await release(page, 'updater_check');
    await expect(updateStatus(page)).toHaveAttribute('role', 'alert');
    await expect(updateStatus(page)).toHaveText(privateFeed ? /Local Network/ : 'Couldn’t check for updates. Try again.');
    await expect(facts(page).last()).toHaveText('2 days ago');
  }
  await page.evaluate((now) => {
    window.__mockBridge?.updaterSetNow(now);
    window.__mockBridge?.updaterSetCheckOutcome({ kind: 'upToDate' });
  }, NOW + 2 * DAY);
  await press(page, CHECK);
  await expect(updateStatus(page)).toHaveText('Scriber is up to date.');
  await expect(facts(page).last()).toHaveText('Just now');
  expect(await effects(page)).toEqual(Array.from({ length: 4 }, () => 'check:manual'));
});

test('release notes are plain text, scrollable and inaccessible when absent', async ({ page }) => {
  await startUpdates(page);
  const lines = Array.from({ length: 20 }, (_, index) => `Change ${index + 1}: <b>plain text</b>`);
  await makeOffer(page, lines.join('\n'));
  await scrollToUpdates(page);
  const region = settings(page).getByRole('region', { name: 'Release notes for Scriber 0.21.0' });
  const about = settings(page).locator('.about');
  await expectNoShift(page, about, () => button(page, NOTES).click());
  await expect(region.getByRole('listitem')).toHaveText(lines);
  await expect(region.locator('b')).toHaveCount(0);
  await expectEveryItemReachable(region.getByRole('listitem'), { container: region, checkAll: true });
  await expectNoShift(page, about, () => button(page, NOTES).click());
  await expect(region).toHaveCount(0);
  await page.evaluate((config) => window.__mockBridge?.updaterConfigure(config), RUNNING);
  await makeOffer(page, null);
  await expect(notesSlot(page)).toHaveAttribute('aria-hidden', 'true');
  await expect(notesSlot(page)).toHaveAttribute('tabindex', '-1');
  await expect(button(page, NOTES)).toHaveCount(0);
});

test('download and verification can finish without consent to install', async ({ page }) => {
  await startUpdates(page);
  await makeOffer(page);
  await hold(page, 'updater_download');
  await hold(page, 'updater_verify');
  await press(page, DOWNLOAD);
  await expect(updateStatus(page)).toHaveText('Downloading Scriber 0.21.0… 0.0 MB');
  await release(page, 'updater_download');
  await expect(updateStatus(page)).toHaveText('Verifying Scriber 0.21.0…');
  await release(page, 'updater_verify');
  await expect(button(page, INSTALL)).toBeEnabled();
  await closeSettings(page);
  await openSettings(page);
  await expect(updateStatus(page)).toHaveText('Scriber 0.21.0 is ready to install.');
  expect(await effects(page)).toEqual(['check:manual', 'download:0.21.0@31']);
  await press(page, INSTALL);
  await expect(action(page)).toHaveText('Restarting…');
  expect(await effects(page)).toEqual(['check:manual', 'download:0.21.0@31', 'install:0.21.0@31']);
});

for (const [blocker, message] of BLOCKERS) {
  test(`installation waits for explicit retry after ${blocker}`, async ({ page }) => {
    await startUpdates(page);
    await makeOffer(page);
    await press(page, DOWNLOAD);
    await page.evaluate((value) => window.__mockBridge?.updaterSetExtraBlockers([value]), blocker);
    await press(page, INSTALL);
    await expect(updateStatus(page)).toHaveText(message);
    await expect(updateStatus(page)).toHaveAttribute('role', 'alert');
    const blocked = ['check:manual', 'download:0.21.0@31', `blocked:${blocker}`];
    expect(await effects(page)).toEqual(blocked);
    await page.evaluate(() => window.__mockBridge?.updaterSetExtraBlockers([]));
    await expect(updateStatus(page)).toHaveText(message);
    expect(await effects(page)).toEqual(blocked);
    await press(page, INSTALL);
    await expect(action(page)).toHaveText('Restarting…');
    expect(await effects(page)).toEqual([...blocked, 'install:0.21.0@31']);
  });
}

for (const phase of ['download', 'verify'] as const) {
  test(`retry after ${phase} failure rechecks the offer and downloads it`, async ({ page }) => {
    await startUpdates(page);
    await makeOffer(page);
    await page.evaluate((value) => window.__mockBridge?.updaterSetDownloadOutcome({ kind: 'error', phase: value }), phase);
    await press(page, DOWNLOAD);
    await expect(updateStatus(page)).toHaveText(`Couldn’t ${phase} the update. Try again.`);
    await page.evaluate(() => window.__mockBridge?.updaterSetDownloadOutcome({ kind: 'ready', bytesTotal: null }));
    await press(page, DOWNLOAD);
    await expect(button(page, INSTALL)).toBeEnabled();
    expect(await effects(page)).toEqual(['check:manual', 'download:0.21.0@31', 'check:manual', 'download:0.21.0@31']);
  });
}

for (const phase of ['swap', 'relaunch'] as const) {
  test(`the ${phase} failure offers the right recovery and retains running identity`, async ({ page }) => {
    await startUpdates(page);
    await page.evaluate((config) => window.__mockBridge?.updaterConfigure(config), { ...RUNNING, channel: 'preview' as const });
    await makeOffer(page);
    await press(page, DOWNLOAD);
    await page.evaluate((value) => window.__mockBridge?.updaterSetInstallOutcome({ kind: 'error', phase: value }), phase);
    await press(page, INSTALL);
    await expect(updateStatus(page)).toHaveText(phase === 'swap' ? 'Couldn’t install the update. Try again.' : /Scriber updated to 0.21.0, but couldn’t reopen/);
    await expect(facts(page)).toHaveText(['0.20.0 (build 30)', 'Preview', 'Just now']);
    await page.evaluate(() => window.__mockBridge?.updaterSetInstallOutcome({ kind: 'installing' }));
    const before = ['check:manual', 'download:0.21.0@31', 'install:0.21.0@31'];
    if (phase === 'swap') {
      await press(page, INSTALL);
      await expect(action(page)).toHaveText('Restarting…');
      expect(await effects(page)).toEqual([...before, 'check:manual', 'download:0.21.0@31', 'install:0.21.0@31']);
    } else {
      await expect(notesSlot(page)).toHaveAttribute('aria-hidden', 'true');
      await press(page, CHECK);
      await expect(button(page, DOWNLOAD)).toBeEnabled();
      expect(await effects(page)).toEqual([...before, 'check:manual']);
    }
  });
}

test('late reads cannot overwrite a newer event or retain a closed panel subscription', async ({ page }) => {
  await page.clock.setFixedTime(NOW * 1000);
  await open(page);
  const [unconfigured, idle, checking, current] = STATES;
  await installSnapshotFrames(page, snapshotFor(unconfigured));
  await page.evaluate(() => {
    const controls = window as unknown as {
      readUpdate: (read: () => Promise<unknown>) => Promise<unknown>;
      updaterListenerCount: number;
      finishRead?: () => void;
      listenersAtRead?: number;
    };
    controls.readUpdate = async (read) => {
      const stale = await read();
      controls.listenersAtRead = controls.updaterListenerCount;
      await new Promise<void>((resolve) => { controls.finishRead = resolve; });
      return stale;
    };
  });
  const listenerCount = () => page.evaluate(() => (window as unknown as { updaterListenerCount: number }).updaterListenerCount);
  await openSettings(page);
  await expect.poll(() => page.evaluate(() => (window as unknown as { listenersAtRead: number }).listenersAtRead)).toBe(1);
  await pushSnapshot(page, snapshotFor(checking));
  await expect(action(page)).toHaveText('Checking…');
  await page.evaluate(() => { (window as unknown as { finishRead: () => void }).finishRead(); });
  await nextFrame(page);
  await expect(action(page)).toHaveText('Checking…');
  await closeSettings(page);
  await expect.poll(listenerCount).toBe(0);
  await pushSnapshot(page, snapshotFor(idle));
  await openSettings(page);
  await expect.poll(listenerCount).toBe(1);
  await pushSnapshot(page, snapshotFor(current));
  await expect(updateStatus(page)).toHaveText('Scriber is up to date.');
  await closeSettings(page);
  await expect.poll(listenerCount).toBe(0);
  await page.evaluate(() => { (window as unknown as { finishRead: () => void }).finishRead(); });
});

test('an updater listener acknowledged after close is immediately released', async ({ page }) => {
  await open(page);
  await installSnapshotFrames(page, snapshotFor(STATES[0]), true);
  await openSettings(page);
  await expect.poll(() => page.evaluate(() => 'finishListen' in window)).toBe(true);
  await closeSettings(page);
  await expect(settings(page).locator('.update-facts')).toHaveCount(0);
  const listeners = await page.evaluate(async () => {
    const controls = window as unknown as { finishListen: () => void; updaterListenerCount: number };
    controls.finishListen();
    await new Promise(requestAnimationFrame);
    return controls.updaterListenerCount;
  });
  expect(listeners).toBe(0);
});

test('bridge read and action failures are visible and recoverable', async ({ page }) => {
  await startUpdates(page);
  await closeSettings(page);
  await page.evaluate(() => { window.__mockBridge?.setFail('updater_state'); });
  await openSettings(page);
  await expect(updateStatus(page)).toHaveText('Couldn’t read update status. Reopen Settings to try again.');
  await expect(updateStatus(page)).toHaveAttribute('role', 'alert');
  await expect(action(page)).toBeDisabled();
  await closeSettings(page);
  await page.evaluate(() => { window.__mockBridge?.setFail('updater_act'); });
  await openSettings(page);
  await press(page, CHECK);
  await expect(updateStatus(page)).toHaveText('Couldn’t start the update action. Try again.');
  await expect(updateStatus(page)).toHaveAttribute('role', 'alert');
  expect(await effects(page)).toEqual([]);
  await page.evaluate(() => { window.__mockBridge?.setFail(null); });
  await press(page, CHECK);
  await expect(updateStatus(page)).toHaveText('Scriber is up to date.');
  expect(await effects(page)).toEqual(['check:manual']);
});

test('every desktop state holds the same boxes and fits the longest copy', async ({ page }) => {
  await page.clock.setFixedTime(NOW * 1000);
  await open(page);
  await installSnapshotFrames(page, snapshotFor(STATES[0]));
  await openSettings(page);
  await expect(updateStatus(page)).toHaveText(STATES[0].message);
  await page.evaluate(async () => { await document.fonts.ready; });
  await scrollToUpdates(page);

  const boxes = () => settings(page).locator('.update-facts, .update-status, .update-status + .switch, .update-action, .update-actions .quiet, .about').evaluateAll(
    (elements) => elements.map((element) => (({ x, y, width, height }) => ({ x, y, width, height }))(element.getBoundingClientRect())),
  );
  const baseline = await boxes();
  const scroll = () => settings(page).locator('.settings-body').evaluate((body) => body.scrollTop);
  const scrollBaseline = await scroll();
  for (const row of STATES) {
    const snapshot = snapshotFor(row);
    await pushSnapshot(page, snapshot);
    await expect(updateStatus(page)).toHaveText(row.message);
    await expect(action(page)).toHaveText(row.label);
    if (row.name === 'available-notes') {
      await expectNoShift(page, action(page), () => button(page, NOTES).click());
      expect(await boxes()).toEqual(baseline);
      await expectNoShift(page, action(page), () => button(page, NOTES).click());
    }
    expect(await scroll(), row.name).toBe(scrollBaseline);
    expect(await boxes(), row.name).toEqual(baseline);
    expect(await updateStatus(page).evaluate((el) => {
      const minHeight = parseFloat(getComputedStyle(el).minHeight);
      const range = document.createRange();
      range.selectNodeContents(el);
      return minHeight > 0 && el.clientHeight >= Math.round(minHeight) && range.getBoundingClientRect().height <= el.clientHeight;
    })).toBe(true);
    if (snapshot.status.status === 'downloading') {
      await pushSnapshot(page, { ...snapshot, status: { ...snapshot.status, bytesTotal: null } });
      await expect(updateStatus(page)).toHaveText('Downloading Scriber 0.21.0… 18.4 MB');
      expect(await boxes()).toEqual(baseline);
    }
  }
  expect(await settings(page).locator('.update-facts dt').first().evaluate((el) => el.getBoundingClientRect().width)).toBeGreaterThanOrEqual(96);
  await expect(facts(page).first()).toHaveCSS('font-variant-numeric', 'tabular-nums');
  await expect(updateStatus(page)).toHaveCSS('font-variant-numeric', 'tabular-nums');
  expect((await action(page).boundingBox())?.width).toBeGreaterThanOrEqual(190);
  await pushSnapshot(page, snapshotFor(STATES[0]));
  expect(await action(page).evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(true);
});

const captureDirectory = process.env.SCRIBER_UPDATE_CAPTURES;
if (captureDirectory) {
  for (const colorScheme of ['light', 'dark'] as const) {
    test.describe(`Updates evidence in ${colorScheme}`, () => {
      test.use({ colorScheme, viewport: { width: 960, height: 720 }, deviceScaleFactor: 2 });
      for (const row of STATES) {
        test(row.name, async ({ page }) => {
          await visitUpdateState(page, row);
          // Keep focus and pointer out of the capture after opening the popover.
          await page.mouse.move(0, 0);
          await page.evaluate(() => { if (document.activeElement instanceof HTMLElement) document.activeElement.blur(); });
          await page.screenshot({ path: join(captureDirectory, `built-${row.name}-desktop-${colorScheme}.png`) });
        });
      }
    });
  }
}

for (const viewport of [{ width: 960, height: 640 }, { width: 1024, height: 768 }, { width: 1440, height: 900 }]) {
  test(`Updates fits the relaunch error with Ollama down at ${viewport.width} × ${viewport.height}`, async ({ page }) => {
    const relaunch = STATES.find((row) => row.name === 'relaunch-error');
    if (!relaunch) throw new Error('missing relaunch error fixture');
    await page.setViewportSize(viewport);
    await open(page, { ollama: 'down' });
    await installSnapshotFrames(page, snapshotFor(STATES[0]));
    await openSettings(page);
    await expect(settings(page).locator('.settings-cols')).toHaveCSS('display', 'grid');
    await expect(settings(page).locator('.status-row .note')).toHaveText('Local AI needs Ollama. Install or start Ollama, then reopen Settings.');
    await expect(updateStatus(page)).toHaveText(STATES[0].message);
    await page.evaluate(async () => { await document.fonts.ready; });
    await scrollToUpdates(page);
    await expectNoShift(page, settings(page).locator('.update-actions'), async () => {
      await expectNoShift(page, settings(page).locator('.about'), async () => {
        await pushSnapshot(page, snapshotFor(relaunch));
        await expect(updateStatus(page)).toHaveText(relaunch.message);
      });
    });
    await expect(updateStatus(page)).toHaveCSS('min-height', '60px');
    await expect(updateStatus(page)).toHaveCSS('height', '60px');
    expect(await updateStatus(page).evaluate((el) => {
      const range = document.createRange();
      range.selectNodeContents(el);
      const text = range.getBoundingClientRect();
      const slot = el.getBoundingClientRect();
      return text.bottom <= slot.bottom && text.right <= slot.right;
    })).toBe(true);
  });
}

test('Release notes fits alongside the update action at 840px of Settings body width', async ({ page }) => {
  const available = STATES.find((row) => row.name === 'available-notes');
  if (!available) throw new Error('missing release notes fixture');
  await page.setViewportSize({ width: 900, height: 640 });
  await open(page);
  await installSnapshotFrames(page, snapshotFor(available));
  await openSettings(page);
  const grid = settings(page).locator('.settings-cols');
  const width = () => grid.evaluate((el) => el.getBoundingClientRect().width);
  await page.setViewportSize({ width: 900 + 840 - await width(), height: 640 });
  expect(await width()).toBe(840);
  await expect(grid).toHaveCSS('display', 'grid');
  await expect(button(page, NOTES)).toBeVisible();
  const boxes = await settings(page).locator('.update-actions').evaluate((el) => ({
    right: el.getBoundingClientRect().right,
    children: [...el.children].map((child) => {
      const { top, left, right } = child.getBoundingClientRect();
      return { top, left, right };
    }),
  }));
  const [update, notes] = boxes.children;
  if (!update || !notes) throw new Error('missing update controls');
  expect(notes.top).toBe(update.top);
  expect(notes.left).toBeGreaterThan(update.right);
  expect(notes.right).toBeLessThanOrEqual(boxes.right);
});
