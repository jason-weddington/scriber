import type { Page } from '@playwright/test';

import type { Mock as MockBridge } from '../../src/lib/mock';
import type { OfferedUpdate, UpdateBlocker, UpdateConfig, UpdaterSnapshot, UpdateStatus } from '../../src/lib/types';
import { expect } from './fixtures';
import { button, open } from './helpers';

export const CHECK = 'Check for updates now';
export const DOWNLOAD = 'Update now';
export const INSTALL = 'Restart and update';
export const DAILY = 'Check for updates automatically every day';
export const NOTES = 'Release notes';
export const NOW = 1_776_000_000;
export const DAY = 86_400;
export const RUNNING: UpdateConfig = { channel: 'stable', installedVersion: '0.20.0', installedBuild: '30' };
export const OFFER: OfferedUpdate = {
  version: '0.21.0',
  build: '31',
  releaseNotes: [
    'Split into parts now keeps the pause you chose when you resume a paused recording.',
    'The Title model list shows models you install while Settings is open.',
    'Fixed a crash when the speech model folder was on a disconnected drive.',
    'Learned spellings are kept when you rename the vocabulary file.',
  ].join('\n'),
};
export const BLOCKERS = [
  ['activeRecording', 'Can’t update while a recording is in progress. Try again when it ends.'],
  ['pausedSession', 'Can’t update while a recording is paused. Finish or discard it, then try again.'],
  ['transcription', 'Can’t update while a transcript is being processed. Try again when it’s done.'],
  ['speechModelDownload', 'Can’t update while a speech model is downloading. Try again when it’s done.'],
  ['libraryAudioEncode', 'Can’t update while the library is saving. Try again in a moment.'],
  ['libraryTitleSummary', 'Can’t update while the library is saving. Try again in a moment.'],
  ['speechModelLifecycle', 'Can’t update while the speech model is switching. Try again in a moment.'],
  ['flushFailed', 'Couldn’t finish saving your settings and library. Try again.'],
] as const satisfies readonly (readonly [UpdateBlocker, string])[];

const recent = { config: RUNNING, lastSuccessfulCheck: NOW };
const earlier = { config: RUNNING, lastSuccessfulCheck: NOW - 2 * DAY };
const available = { ...recent, status: 'available', ...OFFER } as const;
const ready = { ...recent, status: 'readyToRestart' } as const;
const readyCopy = 'Scriber 0.21.0 is ready to install.';
const offeredCopy = 'Scriber 0.21.0 (build 31) is available.';
function failure(kind: 'download' | 'verify' | 'swap' | 'relaunch') {
  return { ...recent, status: 'error', kind, localNetworkHintEligible: false } as const;
}

interface StateCase {
  name: string;
  status: UpdateStatus;
  message: string;
  label: string;
  command?: 'check' | 'download' | 'install';
  primary?: true;
  busy?: true;
  error?: true;
  notes?: true;
}

export const STATES: readonly [StateCase, StateCase, StateCase, StateCase, ...StateCase[]] = [
  { name: 'unconfigured', status: { status: 'unconfigured' }, message: 'Updates aren’t set up for this build.', label: CHECK },
  { name: 'idle', status: { ...recent, status: 'idle', lastSuccessfulCheck: null }, message: '', label: CHECK, command: 'check' },
  { name: 'checking', status: { ...earlier, status: 'checking' }, message: 'Checking for updates…', label: 'Checking…', busy: true },
  { name: 'current', status: { ...recent, status: 'upToDate' }, message: 'Scriber is up to date.', label: CHECK, command: 'check' },
  { name: 'available', status: available, message: offeredCopy, label: DOWNLOAD, command: 'download', primary: true, notes: true },
  { name: 'available-notes', status: available, message: offeredCopy, label: DOWNLOAD, command: 'download', primary: true, notes: true },
  { name: 'downloading', status: { ...recent, status: 'downloading', bytesDownloaded: 18_400_000, bytesTotal: 43_000_000 }, message: 'Downloading Scriber 0.21.0… 18.4 of 43.0 MB', label: 'Downloading…', primary: true, busy: true, notes: true },
  { name: 'verifying', status: { ...recent, status: 'verifying' }, message: 'Verifying Scriber 0.21.0…', label: 'Verifying…', primary: true, busy: true, notes: true },
  { name: 'ready', status: ready, message: readyCopy, label: INSTALL, command: 'install', primary: true, notes: true },
  { name: 'restarting', status: { ...recent, status: 'installing' }, message: readyCopy, label: 'Restarting…', primary: true, busy: true, notes: true },
  { name: 'blocked', status: { ...recent, status: 'blocked', blockers: ['activeRecording'] }, message: BLOCKERS[0][1], label: INSTALL, command: 'install', primary: true, error: true, notes: true },
  { name: 'check-error', status: { ...earlier, status: 'error', kind: 'check', localNetworkHintEligible: false }, message: 'Couldn’t check for updates. Try again.', label: CHECK, command: 'check', error: true },
  { name: 'check-network', status: { ...earlier, status: 'error', kind: 'check', localNetworkHintEligible: true }, message: 'Couldn’t reach the update server. Allow Scriber in System Settings › Privacy & Security › Local Network.', label: CHECK, command: 'check', error: true },
  { name: 'download-error', status: failure('download'), message: 'Couldn’t download the update. Try again.', label: DOWNLOAD, command: 'download', primary: true, error: true, notes: true },
  { name: 'verify-error', status: failure('verify'), message: 'Couldn’t verify the update. Try again.', label: DOWNLOAD, command: 'download', primary: true, error: true, notes: true },
  { name: 'install-error', status: failure('swap'), message: 'Couldn’t install the update. Try again.', label: INSTALL, command: 'install', primary: true, error: true, notes: true },
  { name: 'relaunch-error', status: failure('relaunch'), message: 'Scriber updated to 0.21.0, but couldn’t reopen automatically. Quit and open Scriber again, or reinstall it.', label: CHECK, command: 'check', error: true },
] as const satisfies readonly StateCase[];

export function snapshotFor(row: StateCase): UpdaterSnapshot {
  return { status: row.status, offer: row.notes || row.name === 'relaunch-error' ? OFFER : null };
}

export function settings(page: Page) {
  return page.getByRole('dialog', { name: 'Settings' });
}

export function updateStatus(page: Page) {
  return settings(page).locator('.update-status');
}

export async function openSettings(page: Page): Promise<void> {
  await button(page, 'Settings').click();
  await expect(settings(page)).toBeVisible();
}

export async function closeSettings(page: Page): Promise<void> {
  await settings(page).getByRole('button', { name: 'Close', exact: true }).click();
  await expect(settings(page)).toBeHidden();
}

export async function startUpdates(page: Page) {
  await page.clock.setFixedTime(NOW * 1000);
  await open(page);
  await page.evaluate(({ config, now }) => {
    window.__mockBridge?.updaterConfigure(config);
    window.__mockBridge?.updaterSetNow(now);
  }, { config: RUNNING, now: NOW });
  await openSettings(page);
  await expect(button(page, CHECK)).toBeEnabled();
}

export async function scrollToUpdates(page: Page): Promise<void> {
  // Opening Settings loads a font for the first time, and the speech model list
  // changes height when it arrives: measured before then, the panel still moves.
  await page.evaluate(async () => { await document.fonts.ready; });
  await settings(page).locator('.settings-body').evaluate((body) => { body.scrollTop = body.scrollHeight; });
}

// The live mock emits all progress chunks in one turn. Freeze bridge snapshots
// at the subscription boundary to measure each individual rendered frame.
const mockModuleUrl = '/src/lib/mock.ts';
type SnapshotControls = {
  deliverUpdate: (next: UpdaterSnapshot) => void;
  updaterListenerCount: number;
  readUpdate: (read: () => Promise<UpdaterSnapshot>) => Promise<UpdaterSnapshot>;
};

export async function installSnapshotFrames(page: Page, initial: UpdaterSnapshot, holdListener = false): Promise<void> {
  await page.evaluate(async ({ url, initial, holdListener }) => {
    const { Mock } = await import(url) as { Mock: typeof MockBridge };
    const proto = Mock.prototype;
    const controls = window as unknown as SnapshotControls & { finishListen?: () => void };
    const listeners = new Set<(next: UpdaterSnapshot) => void>();
    let snapshot = initial;
    controls.deliverUpdate = (next) => {
      snapshot = next;
      for (const listener of listeners) listener(next);
    };
    Object.defineProperty(controls, 'updaterListenerCount', { get: () => listeners.size });
    controls.readUpdate = (read) => read();
    proto.updaterState = () => controls.readUpdate(() => Promise.resolve(snapshot));
    const listen: MockBridge['onUpdaterChanged'] = (listener) => {
      listeners.add(listener);
      return () => { listeners.delete(listener); };
    };
    if (holdListener) {
      // Simulate the native asynchronous listener acknowledgement.
      Object.defineProperty(proto, 'onUpdaterChanged', {
        value: async (listener: Parameters<typeof listen>[0]) => {
          await new Promise<void>((resolve) => { controls.finishListen = resolve; });
          const unsubscribe = listen(listener);
          listener(snapshot);
          return unsubscribe;
        },
      });
    } else {
      proto.onUpdaterChanged = listen;
    }
  }, { url: mockModuleUrl, initial, holdListener });
}

export async function pushSnapshot(page: Page, snapshot: UpdaterSnapshot): Promise<void> {
  await page.evaluate((next) => { (window as unknown as SnapshotControls).deliverUpdate(next); }, snapshot);
}

export async function visitUpdateState(page: Page, row: StateCase): Promise<void> {
  await page.clock.setFixedTime(NOW * 1000);
  const optIn = row.status.status !== 'unconfigured' && row.status.status !== 'idle';
  await open(page, optIn ? { autoCheckUpdates: 'on' } : {});
  await installSnapshotFrames(page, snapshotFor(row));
  await openSettings(page);
  await expect(updateStatus(page)).toHaveText(row.message);
  await expect(updateStatus(page)).toHaveAttribute('role', row.error ? 'alert' : 'status');
  await scrollToUpdates(page);
  if (row.name === 'available-notes') await button(page, NOTES).click();
}
