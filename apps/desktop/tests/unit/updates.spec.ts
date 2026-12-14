import { expect, test } from '@playwright/test';

import { lastChecked, presentUpdate } from '../../src/lib/updates';
import { BLOCKERS, DAY, NOW, OFFER, RUNNING, STATES, snapshotFor } from '../e2e/update-helpers';

for (const row of STATES) {
  test(`presents ${row.name}`, () => {
    const snapshot = snapshotFor(row);
    expect(presentUpdate(snapshot)).toEqual({
      message: row.message,
      action: {
        label: row.label,
        command: row.command ?? null,
        primary: row.primary ?? false,
        busy: row.busy ?? false,
        disabled: row.command === undefined,
      },
      notes: row.notes ? OFFER.releaseNotes?.split('\n') : [],
      error: row.error ?? false,
    });
  });
}

test('formats the last successful check across checking and failure', () => {
  expect(lastChecked(null, NOW * 1000)).toBe('Never');
  expect(lastChecked(NOW, NOW * 1000)).toBe('Just now');
  expect(lastChecked(NOW - 60, NOW * 1000)).toBe('1 minute ago');
  expect(lastChecked(NOW - 3600, NOW * 1000)).toBe('1 hour ago');
  for (const row of STATES.filter(({ name }) => ['checking', 'check-error', 'check-network'].includes(name))) {
    const { status } = snapshotFor(row);
    if (status.status === 'unconfigured') throw new Error('Expected configuration');
    expect(lastChecked(status.lastSuccessfulCheck, NOW * 1000)).toBe('2 days ago');
  }
  expect(lastChecked(NOW - DAY * 2, NOW * 1000)).toBe('2 days ago');
});

test('formats unknown totals, alternate release identities and plain note lines', () => {
  const offer = { version: '1.3.5', build: '405', releaseNotes: 'alpha\r\n\r\n <b>beta</b> \nalpha' };
  const status = { status: 'downloading', config: RUNNING, lastSuccessfulCheck: NOW, bytesDownloaded: 18_400_000, bytesTotal: null } as const;
  expect(presentUpdate({ offer, status })).toMatchObject({
    message: 'Downloading Scriber 1.3.5… 18.4 MB',
    notes: ['alpha', '<b>beta</b>', 'alpha'],
  });
  expect(presentUpdate({ status, offer: { ...offer, releaseNotes: null } }).notes).toEqual([]);
  expect(presentUpdate({ status, offer: null }).notes).toEqual([]);
});

test('keeps installation blockers readable in bridge order', () => {
  const base = { status: 'blocked', config: RUNNING, lastSuccessfulCheck: NOW } as const;
  for (const [blocker, message] of BLOCKERS) {
    expect(presentUpdate({ status: { ...base, blockers: [blocker] }, offer: OFFER }).message).toBe(message);
  }
  expect(presentUpdate({ status: { ...base, blockers: ['pausedSession', 'flushFailed'] }, offer: OFFER }).message).toBe(BLOCKERS[1][1]);
  expect(presentUpdate({ status: { ...base, blockers: [] }, offer: OFFER }).message).toBe('Couldn’t install the update. Try again.');
});

test('ignores the Local Network flag on failures outside check', () => {
  for (const row of STATES) {
    if (row.status.status !== 'error' || row.status.kind === 'check') continue;
    const { offer } = snapshotFor(row);
    expect(presentUpdate({ status: { ...row.status, localNetworkHintEligible: true }, offer }).message).toBe(row.message);
  }
  expect(presentUpdate({
    status: { status: 'error', kind: 'relaunch', config: RUNNING, lastSuccessfulCheck: NOW, localNetworkHintEligible: false },
    offer: null,
  }).message).toContain('Scriber updated to a new version');
});
