import AxeBuilder from '@axe-core/playwright';
import type { Page } from '@playwright/test';

import { expect, test } from './fixtures';

import { button, hold, open, press, release, status } from './helpers';

// axe-core over every state the window can be in, in light and dark. Any
// violation fails, whatever its impact: a contrast miss in dark mode is as
// real as a missing label.

async function expectNoViolations(page: Page): Promise<void> {
  const results = await new AxeBuilder({ page }).analyze();
  expect(results.violations.map((v) => `${v.id}: ${v.help} (${String(v.nodes.length)})`)).toEqual([]);
}

/**
 * Keeps Copy's green check up. It clears after 2 s and a scan can take longer
 * on a busy host, which would scan the wrong state. A clock cannot hold it:
 * axe waits on timers of its own, so only that one timer is dropped.
 * Each dropped timer is counted in window.__droppedCopyTimers; the copied tests
 * assert exactly one drop per Copy press, so they fail if CopyButton stops using
 * a 2000 ms setTimeout. That the check clears after 2 s is covered by the
 * fake-clock tests in dictation.spec.ts (copiedAt60s).
 */
async function keepCheck(page: Page): Promise<void> {
  await page.addInitScript(() => {
    const w = window as unknown as { __droppedCopyTimers: number };
    w.__droppedCopyTimers = 0;
    const real = window.setTimeout.bind(window);
    window.setTimeout = ((fn: TimerHandler, ms?: number, ...rest: unknown[]) => {
      if (ms === 2000) {
        w.__droppedCopyTimers++;
        return 0;
      }
      return real(fn, ms, ...rest);
    }) as typeof window.setTimeout;
  });
}

function droppedTimers(page: Page): Promise<number> {
  return page.evaluate(() => (window as unknown as { __droppedCopyTimers: number }).__droppedCopyTimers);
}

for (const colorScheme of ['light', 'dark'] as const) {
  test.describe(`${colorScheme} mode`, () => {
    test.use({ colorScheme });

    test('finished, just copied', async ({ page }) => {
      await keepCheck(page);
      await open(page);
      await press(page, 'New', 'Record', 'Done');
      const before = await droppedTimers(page);
      await press(page, 'Copy');
      await expect(page.locator('button.copy.copied')).toBeVisible();
      expect((await droppedTimers(page)) - before).toBe(1);
      await expectNoViolations(page);
    });

    test('finished, having learned a word', async ({ page }) => {
      await keepCheck(page);
      await open(page);
      await press(page, 'New', 'Record', 'Done');
      await page.getByRole('textbox', { name: 'Transcript' }).fill('This is part 1 of the Dictation.');
      await press(page, 'Copy');
      await expect(page.getByText('Learned: Dictation')).toBeVisible();
      await expect(page.getByRole('button', { name: 'Undo' })).toBeVisible();
      await expectNoViolations(page);
    });

    test('finished, having learned five words', async ({ page }) => {
      await keepCheck(page);
      await open(page);
      await press(page, 'New', 'Record', 'Pause', 'Resume', 'Done');
      await page
        .getByRole('textbox', { name: 'Transcript' })
        .fill('This IS part 1 OF the Dictation.\n\nThis is PART 2 of THE dictation.');
      await press(page, 'Copy');
      await expect(page.getByText('Copied to the clipboard. Learned: IS, OF, Dictation, PART, THE.')).toBeVisible();
      await expect(page.getByRole('button', { name: 'Undo' })).toBeVisible();
      await expectNoViolations(page);
    });

    test('a library entry just copied', async ({ page }) => {
      await keepCheck(page);
      await open(page, { library: '3' });
      await page.locator('#library li').nth(1).getByRole('button').first().click();
      const before = await droppedTimers(page);
      await press(page, 'Copy');
      await expect(page.locator('button.copy.copied')).toBeVisible();
      expect((await droppedTimers(page)) - before).toBe(1);
      await expectNoViolations(page);
    });

    test('idle', async ({ page }) => {
      await open(page);
      await expect(status(page)).toHaveText('Click New to start a dictation.');
      await expectNoViolations(page);
    });

    test('the window in full screen', async ({ page }) => {
      await open(page, { fullscreen: '1' });
      await expect(page.locator('.band')).toHaveClass(/\bfullscreen\b/);
      await expectNoViolations(page);
    });

    test('ready', async ({ page }) => {
      await open(page);
      await press(page, 'New');
      await expect(status(page)).toHaveText('Click Record and start talking.');
      await expectNoViolations(page);
    });

    test('recording', async ({ page }) => {
      await open(page);
      await press(page, 'New', 'Record');
      await expect(status(page)).toContainText('Recording.');
      await expectNoViolations(page);
    });

    test('paused, transcribing in the background', async ({ page }) => {
      await open(page);
      await hold(page, 'transcribe');
      await press(page, 'New', 'Record', 'Pause');
      await expect(status(page)).toContainText('Transcribing 1 part');
      await expectNoViolations(page);
      await release(page, 'transcribe');
    });

    test('paused, with the transcript so far', async ({ page }) => {
      await open(page);
      await press(page, 'New', 'Record', 'Pause');
      await expect(page.getByRole('region', { name: 'Heard so far' })).toBeVisible();
      await expectNoViolations(page);
    });

    test('recording, with the transcript so far', async ({ page }) => {
      await open(page);
      await press(page, 'New', 'Record', 'Pause');
      await expect(page.getByRole('region', { name: 'Heard so far' })).toBeVisible();
      await press(page, 'Resume');
      await expect(button(page, 'Pause')).toBeVisible();
      await expectNoViolations(page);
    });

    test('transcribing', async ({ page }) => {
      await open(page);
      await hold(page, 'transcribe');
      await press(page, 'New', 'Record', 'Done');
      await expect(status(page)).toContainText('Transcribing the last');
      await expectNoViolations(page);
      await release(page, 'transcribe');
    });

    test('transcribing, waiting for the cleanup', async ({ page }) => {
      await open(page, { cleanup: 'on', hold: 'cleanup' });
      await press(page, 'New', 'Record', 'Done');
      await expect(status(page)).toHaveText('Post-processing with local AI…');
      await expectNoViolations(page);
      await release(page, 'cleanup');
    });

    test('finished', async ({ page }) => {
      await open(page);
      await press(page, 'New', 'Record', 'Done');
      await expect(page.getByRole('textbox', { name: 'Transcript' })).toBeVisible();
      await expectNoViolations(page);
    });

    test('failed', async ({ page }) => {
      await open(page, { transcribe: 'fail' });
      await press(page, 'New', 'Record', 'Done');
      await expect(page.getByRole('button', { name: 'Retry' })).toBeVisible();
      await expectNoViolations(page);
    });

    test('the speech model downloading', async ({ page }) => {
      await open(page, { model: 'download', hold: 'download' });
      await press(page, 'New');
      await expect(page.getByRole('progressbar')).toBeVisible();
      await expectNoViolations(page);
      await release(page, 'download');
    });

    test('the speech model download failed', async ({ page }) => {
      await open(page, { model: 'fail' });
      await expect(page.getByRole('button', { name: 'Retry download' })).toBeVisible();
      await expectNoViolations(page);
    });

    test('recording, with the waveform moving', async ({ page }) => {
      await open(page);
      await press(page, 'New', 'Record');
      await expect(page.locator('.wave')).toHaveAttribute('data-count', /^[1-9]/);
      await expectNoViolations(page);
    });

    test('paused, with the waveform frozen, and reduced motion', async ({ page }) => {
      await page.emulateMedia({ reducedMotion: 'reduce' });
      await open(page);
      await press(page, 'New', 'Record');
      await expect(page.locator('.level')).toBeVisible();
      await press(page, 'Pause');
      await expectNoViolations(page);
    });

    test('the library open and empty', async ({ page }) => {
      await open(page);
      await expect(page.getByRole('navigation', { name: 'Recordings' })).toContainText('No recordings yet.');
      await expectNoViolations(page);
    });

    test('the library open with entries', async ({ page }) => {
      await open(page, { library: '3' });
      await expect(page.locator('#library li')).toHaveCount(3);
      await expectNoViolations(page);
    });

    test('the library with two day groups', async ({ page }) => {
      await page.clock.setFixedTime(Date.UTC(2026, 9, 28, 12));
      await open(page, { library: '3' });
      await press(page, 'New', 'Record', 'Done');
      await expect(page.getByRole('textbox', { name: 'Transcript' })).toHaveValue(/^This is part 1 of the dictation\./);
      await expect(page.locator('#library .day')).toHaveText(['Today', 'Oct 26']);
      await expectNoViolations(page);
    });

    test('the library grouped by day at the narrowest width', async ({ page }) => {
      await page.clock.setFixedTime(Date.UTC(2026, 9, 27, 12));
      await open(page, { library: '3', libraryWidth: '110' });
      await page.locator('#library li').nth(1).getByRole('button').first().click();
      await expectNoViolations(page);
    });

    test('the drawer handle focused', async ({ page }) => {
      await open(page, { library: '3' });
      await page.locator('.library-handle').focus();
      await expectNoViolations(page);
    });

    test('a library entry selected', async ({ page }) => {
      await open(page, { library: '3' });
      await page.locator('#library li').nth(1).getByRole('button').first().click();
      await expect(page.getByRole('textbox', { name: 'Transcript' })).toHaveValue('This is preloaded recording number 2.');
      await expectNoViolations(page);
    });

    test('a library entry playing, the slider focused', async ({ page }) => {
      await open(page, { library: '3' });
      await page.locator('#library li').nth(1).getByRole('button').first().click();
      await expect(page.locator('.player-time')).toHaveText('0:00 / 0:03');
      await page.getByRole('button', { name: 'Play recording' }).click();
      await expect(page.getByRole('button', { name: 'Pause recording' })).toBeVisible();
      await page.getByRole('slider', { name: 'Playback position' }).focus();
      await expectNoViolations(page);
    });

    test('a library entry that kept no audio', async ({ page }) => {
      await open(page, { library: '3', audio: 'none' });
      await page.locator('#library li').nth(1).getByRole('button').first().click();
      await expect(page.getByRole('textbox', { name: 'Transcript' })).toHaveValue('This is preloaded recording number 2.');
      await expect(page.getByRole('button', { name: 'Play recording' })).toBeDisabled();
      await expectNoViolations(page);
    });

    test('a library entry whose audio cannot be played', async ({ page }) => {
      await open(page, { library: '3', audio: 'broken' });
      await page.locator('#library li').nth(1).getByRole('button').first().click();
      await expect(page.getByRole('main').getByRole('alert')).toHaveText("Could not play this recording's audio.");
      await expectNoViolations(page);
    });

    test('the delete confirmation open', async ({ page }) => {
      await open(page, { library: '3' });
      await page.locator('#library li').nth(1).hover();
      await page.locator('#library li').nth(1).getByRole('button', { name: 'Move to Trash' }).click();
      await expect(page.getByRole('dialog', { name: 'Move this recording to the Trash?' })).toBeVisible();
      await expectNoViolations(page);
    });

    test('selecting recordings, two checked', async ({ page }) => {
      await open(page, { library: '3' });
      await page.getByRole('button', { name: 'Select recordings' }).click();
      await page.getByRole('checkbox').nth(0).check();
      await page.getByRole('checkbox').nth(2).check();
      await expect(page.getByRole('group', { name: 'Selected recordings' })).toContainText('2 selected');
      await expectNoViolations(page);
    });

    test('selecting recordings, none checked yet', async ({ page }) => {
      await open(page, { library: '3' });
      await page.getByRole('button', { name: 'Select recordings' }).click();
      await expect(page.getByRole('group', { name: 'Selected recordings' })).toContainText('0 selected');
      await expectNoViolations(page);
    });

    test('the delete confirmation for three recordings', async ({ page }) => {
      await open(page, { library: '3' });
      await page.getByRole('button', { name: 'Select recordings' }).click();
      for (const box of await page.getByRole('checkbox').all()) await box.check();
      await page.getByRole('group', { name: 'Selected recordings' }).getByRole('button', { name: 'Move to Trash' }).click();
      await expect(page.getByRole('dialog', { name: 'Move 3 recordings to the Trash?' })).toBeVisible();
      await expectNoViolations(page);
    });

    test('moved to the Trash, Undo offered in the recorder', async ({ page }) => {
      await open(page, { library: '3' });
      await page.locator('#library li').nth(1).getByRole('button', { name: 'Move to Trash' }).click();
      await page.locator('dialog.confirm').getByRole('button', { name: 'Move to Trash' }).click();
      await expect(status(page)).toHaveText('Moved to the Trash.');
      await expect(page.getByRole('main').getByRole('button', { name: 'Undo' })).toBeVisible();
      await expectNoViolations(page);
    });

    test('moved to the Trash, Undo offered beside a shown entry', async ({ page }) => {
      await open(page, { library: '3' });
      await page.locator('#library li').first().getByRole('button').first().click();
      await page.locator('#library li').nth(1).getByRole('button', { name: 'Move to Trash' }).click();
      await page.locator('dialog.confirm').getByRole('button', { name: 'Move to Trash' }).click();
      await expect(page.locator('.entry-status')).toHaveText('Moved to the Trash.');
      await expectNoViolations(page);
    });

    test('a delete that moved only some', async ({ page }) => {
      await open(page, { library: '3', refuseMove: '20261026-085900' });
      await page.getByRole('button', { name: 'Select recordings' }).click();
      for (const box of await page.getByRole('checkbox').all()) await box.check();
      await page.getByRole('group', { name: 'Selected recordings' }).getByRole('button', { name: 'Move to Trash' }).click();
      await page.locator('dialog.confirm').getByRole('button', { name: 'Move to Trash' }).click();
      await expect(status(page)).toHaveText('Moved 2 of 3 to the Trash: the folder is in use.');
      await expectNoViolations(page);
    });

    test('a library entry being edited', async ({ page }) => {
      await open(page, { library: '3' });
      await page.locator('#library li').nth(1).getByRole('button').first().click();
      await page.getByRole('main').getByRole('button', { name: 'Edit transcript' }).click();
      await expect(page.locator('#entry-transcript')).toBeFocused();
      await page.locator('#entry-transcript').fill('Edited words.');
      await expectNoViolations(page);
    });

    test('a library entry just saved, having learned a word', async ({ page }) => {
      await open(page, { library: '3' });
      await page.locator('#library li').nth(1).getByRole('button').first().click();
      await page.getByRole('main').getByRole('button', { name: 'Edit transcript' }).click();
      await page.locator('#entry-transcript').fill('This is Preloaded recording number 2.');
      await page.keyboard.press('Meta+s');
      await expect(page.locator('.entry-status')).toHaveText('Saved. Learned: Preloaded.');
      await expectNoViolations(page);
    });

    test('the discard confirmation open', async ({ page }) => {
      await open(page, { library: '3' });
      await page.locator('#library li').nth(1).getByRole('button').first().click();
      await page.getByRole('main').getByRole('button', { name: 'Edit transcript' }).click();
      await page.locator('#entry-transcript').fill('Unsaved.');
      await page.locator('#library li').nth(0).getByRole('button').first().click();
      await expect(page.getByRole('dialog', { name: 'Discard your edits?' })).toBeVisible();
      await expectNoViolations(page);
    });

    test('a library entry showing its changes, the toggle focused', async ({ page }) => {
      await open(page, { library: '3', raw: '1' });
      await page.locator('#library li').nth(1).getByRole('button').first().click();
      await page.getByRole('main').getByRole('button', { name: 'Show changes' }).click();
      await expect(page.getByRole('region', { name: "Changes from Whisper's text" }).locator('ins')).toHaveCount(2);
      await expectNoViolations(page);
    });

    test('a library entry being transcribed again', async ({ page }) => {
      await open(page, { library: '3', hold: 'transcribe' });
      await page.locator('#library li').nth(1).getByRole('button').first().click();
      await page.getByRole('main').getByRole('button', { name: 'Transcribe again' }).click();
      await expect(page.locator('.entry-status')).toHaveText('Transcribing this recording again…');
      await expectNoViolations(page);
    });

    test('a library entry whose redo failed', async ({ page }) => {
      await open(page, { library: '3', redo: 'fail' });
      await page.locator('#library li').nth(1).getByRole('button').first().click();
      await page.getByRole('main').getByRole('button', { name: 'Clean up again with local AI' }).click();
      await expect(page.getByRole('main').getByRole('alert')).toHaveText('Could not clean up this recording again: connection refused.');
      await expectNoViolations(page);
    });

    test('the finished session showing its changes', async ({ page }) => {
      await open(page);
      await press(page, 'New', 'Record', 'Done');
      await page.locator('#transcript').fill('This is part one of the dictation, edited.');
      await press(page, 'Copy');
      await press(page, 'Show changes');
      await expect(page.getByRole('region', { name: "Changes from Whisper's text" }).locator('del')).toHaveCount(2);
      await expectNoViolations(page);
    });

    test('a library entry being renamed', async ({ page }) => {
      await open(page, { library: '3' });
      await page.locator('#library li').nth(1).getByRole('button').first().click();
      await page.getByRole('main').getByRole('button', { name: 'Rename' }).click();
      await expect(page.getByRole('textbox', { name: 'Name' })).toBeFocused();
      await expectNoViolations(page);
    });

    test('a library entry refused a blank name', async ({ page }) => {
      await open(page, { library: '3' });
      await page.locator('#library li').nth(1).getByRole('button').first().click();
      await page.getByRole('main').getByRole('button', { name: 'Rename' }).click();
      await page.getByRole('textbox', { name: 'Name' }).fill(' ');
      await page.getByRole('textbox', { name: 'Name' }).press('Enter');
      await expect(page.getByRole('main').getByRole('alert')).toHaveText('A recording needs a name.');
      await expectNoViolations(page);
    });

    test('a library entry just exported, its trash button hovered', async ({ page }) => {
      await open(page, { library: '3' });
      await page.locator('#library li').nth(1).getByRole('button').first().click();
      await page.getByRole('main').getByRole('button', { name: 'Export…' }).click();
      await expect(page.locator('.entry-status')).toHaveText('Exported to Preloaded recording number 2.md.');
      await page.getByRole('main').getByRole('button', { name: 'Move to Trash' }).hover();
      await expectNoViolations(page);
    });

    test('the library searched, some matching', async ({ page }) => {
      await open(page, { library: '12' });
      await page.getByRole('searchbox', { name: 'Search recordings' }).fill('number 1');
      await expect(page.locator('#library li')).toHaveCount(4);
      await expectNoViolations(page);
    });

    test('the library searched, none matching', async ({ page }) => {
      await open(page, { library: '3' });
      await page.getByRole('searchbox', { name: 'Search recordings' }).fill('nowhere');
      await expect(page.locator('#library')).toContainText('No recordings match.');
      await expectNoViolations(page);
    });

    test('a library entry shown, its row hovered', async ({ page }) => {
      await open(page, { library: '3' });
      await page.locator('#library li').nth(1).getByRole('button').first().click();
      await page.locator('#library li').nth(0).hover();
      await expect(page.getByRole('main').getByRole('button', { name: 'Move to Trash' })).toBeVisible();
      await expectNoViolations(page);
    });

    test('the settings modal open', async ({ page }) => {
      await open(page, { library: '3' });
      await page.getByRole('button', { name: 'Settings', exact: true }).click();
      await expect(page.getByRole('switch')).toHaveCount(4);
      await expect(page.getByRole('switch', { name: 'Play a sound when the transcript is copied' })).toBeVisible();
      await expect(page.getByText('Scriber needs Accessibility permission to paste.')).toBeVisible();
      await expect(page.getByRole('switch', { name: 'Enable post-processing with local AI (Ollama)' })).toBeVisible();
      await expect(page.getByText('Version 0.0.0-mock')).toBeVisible();
      await expectNoViolations(page);
    });

    test('the settings modal with the text editor failing', async ({ page }) => {
      await open(page, { fail: 'vocabulary_open' });
      await page.getByRole('button', { name: 'Settings', exact: true }).click();
      await page.getByRole('group', { name: 'Vocabulary file', exact: true }).getByRole('button', { name: 'Open in Text Editor' }).click();
      await expect(page.getByRole('dialog', { name: 'Settings' }).getByRole('alert')).toHaveText(
        'Could not open the vocabulary file: no text editor.',
      );
      await expectNoViolations(page);
    });

    test('the vocabulary editor open', async ({ page }) => {
      await open(page, { terms: 'some' });
      await page.getByRole('button', { name: 'Settings', exact: true }).click();
      await page.getByRole('button', { name: 'Manage vocabulary…' }).click();
      await expect(page.getByRole('dialog', { name: 'Vocabulary', exact: true }).getByRole('listitem')).toHaveCount(3);
      await page.getByRole('button', { name: 'Remove SQL' }).focus();
      await expectNoViolations(page);
    });

    test('the learned vocabulary editor open', async ({ page }) => {
      await open(page, { terms: 'some' });
      await page.getByRole('button', { name: 'Settings', exact: true }).click();
      await page.getByRole('button', { name: 'Manage learned vocabulary…' }).click();
      await expect(page.getByRole('button', { name: 'Move to vocabulary: tightbeam' })).toBeVisible();
      await page.getByRole('listitem').first().hover();
      await expectNoViolations(page);
    });

    test('the vocabulary editor with a filter that matches nothing', async ({ page }) => {
      await open(page, { terms: 'some' });
      await page.getByRole('button', { name: 'Settings', exact: true }).click();
      await page.getByRole('button', { name: 'Manage vocabulary…' }).click();
      await page.getByRole('textbox', { name: 'Filter terms' }).fill('zzz');
      await expect(page.getByText('No terms match “zzz”.')).toBeVisible();
      await expectNoViolations(page);
    });

    test('the vocabulary editor with an error', async ({ page }) => {
      await open(page, { terms: 'some' });
      await page.getByRole('button', { name: 'Settings', exact: true }).click();
      await page.getByRole('button', { name: 'Manage vocabulary…' }).click();
      await page.getByRole('textbox', { name: 'New term' }).fill('tauri');
      await page.getByRole('button', { name: 'Add term' }).click();
      await expect(page.getByRole('dialog', { name: 'Vocabulary', exact: true }).getByRole('alert')).toHaveText('That term is already in the vocabulary.');
      await expectNoViolations(page);
    });

    test('the settings modal listing the models', async ({ page }) => {
      await open(page, { hold: 'ollama_models' });
      await page.getByRole('button', { name: 'Settings', exact: true }).click();
      await expect(page.getByRole('combobox', { name: 'Title model' })).toBeDisabled();
      await expectNoViolations(page);
    });

    test('the settings modal with the models listed', async ({ page }) => {
      await open(page);
      await page.getByRole('button', { name: 'Settings', exact: true }).click();
      await expect(page.getByRole('combobox', { name: 'Title model' })).toBeEnabled();
      await expectNoViolations(page);
    });

    test('the settings modal with Ollama unavailable', async ({ page }) => {
      await open(page, { ollama: 'down' });
      await page.getByRole('button', { name: 'Settings', exact: true }).click();
      await expect(page.getByText('Local AI needs Ollama. Start Ollama, then reopen Settings.')).toBeVisible();
      await expectNoViolations(page);
    });

    test('the settings modal with Claude as the cleanup backend', async ({ page }) => {
      await open(page, { cleanup: 'on', cleanupBackend: 'claude' });
      await page.getByRole('button', { name: 'Settings', exact: true }).click();
      await expect(page.getByRole('switch', { name: 'Enable post-processing with Claude' })).toBeChecked();
      await expect(page.getByText('Transcripts are sent to Anthropic through your claude CLI. About $0.0025 per cleanup.')).toBeVisible();
      await expect(page.getByRole('combobox', { name: 'Post-processing model' })).toBeDisabled();
      await expectNoViolations(page);
    });

    test('the settings modal with the paste on and the permission granted', async ({ page }) => {
      await open(page, { pasteIntoApp: 'on', pastePermission: 'granted' });
      await page.getByRole('button', { name: 'Settings', exact: true }).click();
      await expect(page.getByRole('switch', { name: 'Paste into the app you were using' })).toBeChecked();
      await expect(page.getByText('Scriber has Accessibility permission to paste.')).toBeVisible();
      await page.getByRole('button', { name: 'Open System Settings…' }).hover();
      await expectNoViolations(page);
    });

    test('the settings modal over a recording', async ({ page }) => {
      await open(page);
      await press(page, 'New', 'Record');
      await page.getByRole('button', { name: 'Settings', exact: true }).click();
      await expect(page.getByRole('switch')).toHaveCount(4);
      await expectNoViolations(page);
    });

    test('the microphone control in ready', async ({ page }) => {
      await open(page);
      await press(page, 'New');
      await expect(page.getByRole('button', { name: 'Microphone: Jabra Evolve 65' })).toBeVisible();
      await expectNoViolations(page);
    });

    test('the microphone menu open', async ({ page }) => {
      await open(page);
      await press(page, 'New');
      await page.getByRole('button', { name: /^Microphone/ }).click();
      await expect(page.getByRole('menuitemradio', { name: 'AirPods Pro' })).toBeVisible();
      await expectNoViolations(page);
    });

    test('the microphone menu open with the listing failed', async ({ page }) => {
      await open(page, { fail: 'input_devices' });
      await press(page, 'New');
      await page.getByRole('button', { name: /^Microphone/ }).click();
      await expect(page.getByRole('alert')).toHaveText('Mock failure: input_devices');
      await expectNoViolations(page);
    });

    test('recording with the fallback notice', async ({ page }) => {
      await open(page, { inputDevice: 'Gone Mic' });
      await press(page, 'New', 'Record');
      await expect(status(page)).toContainText('Gone Mic is not available');
      await expectNoViolations(page);
    });

    test('ready, Record meeting focused, with the earphones hint', async ({ page }) => {
      await open(page);
      await press(page, 'New');
      await button(page, 'Record meeting').focus();
      await expect(page.locator('main .hint')).toBeVisible();
      await expectNoViolations(page);
    });

    test('the meeting consent open', async ({ page }) => {
      await open(page);
      await press(page, 'New', 'Record meeting');
      await expect(page.getByRole('dialog', { name: 'Record a meeting?' })).toBeVisible();
      await expectNoViolations(page);
    });

    test('recording a meeting, both meters moving', async ({ page }) => {
      await open(page, { meetingConsent: '1' });
      await press(page, 'New', 'Record meeting');
      await expect(page.locator('main .meter.others .wave')).toHaveAttribute('data-count', /^[1-9]/);
      await expect(page.locator('main .meter.labelled:not(.others) .wave')).toHaveAttribute('data-count', /^[1-9]/);
      await expectNoViolations(page);
    });

    test('a meeting paused, both meters frozen', async ({ page }) => {
      await open(page, { meetingConsent: '1' });
      await press(page, 'New', 'Record meeting');
      await expect(page.locator('main .meter.others .wave')).toHaveAttribute('data-count', /^[1-9]/);
      await press(page, 'Pause');
      await expect(page.locator('main .meter.frozen')).toHaveCount(2);
      await expectNoViolations(page);
    });

    test('a meeting not hearing the others, Open System Settings… offered', async ({ page }) => {
      await open(page, { meetingConsent: '1', others: 'fail' });
      await press(page, 'New', 'Record meeting');
      await expect(button(page, 'Open System Settings…')).toBeVisible();
      await expectNoViolations(page);
    });

    test('a finished meeting, Open meeting offered', async ({ page }) => {
      await open(page, { meetingConsent: '1' });
      await hold(page, 'notes');
      await press(page, 'New', 'Record meeting', 'Done');
      await expect(button(page, 'Open meeting')).toBeVisible();
      await expectNoViolations(page);
      await release(page, 'notes');
    });

    test('a finished meeting whose system audio was silent', async ({ page }) => {
      await open(page, { meetingConsent: '1', others: 'silent' });
      await press(page, 'New', 'Record meeting', 'Done');
      await expect(page.locator('main .status-row [role="alert"]')).toBeVisible();
      await expectNoViolations(page);
    });

    test('a meeting entry with its notes, the notes focused', async ({ page }) => {
      await open(page, { meetingConsent: '1' });
      await press(page, 'New', 'Record meeting', 'Done', 'Open meeting');
      await page.getByRole('region', { name: 'Meeting notes' }).focus();
      await expectNoViolations(page);
    });

    test('a meeting entry whose notes failed', async ({ page }) => {
      await open(page, { meetingConsent: '1', notes: 'fail' });
      await hold(page, 'notes');
      await press(page, 'New', 'Record meeting', 'Done', 'Open meeting');
      await release(page, 'notes');
      await expect(page.locator('main .status-row [role="alert"]')).toBeVisible();
      await expectNoViolations(page);
    });

    test('a meeting entry writing its notes', async ({ page }) => {
      await open(page, { meetingConsent: '1' });
      await hold(page, 'notes');
      await press(page, 'New', 'Record meeting', 'Done', 'Open meeting');
      await expect(button(page, 'Write notes')).toBeDisabled();
      await expectNoViolations(page);
      await release(page, 'notes');
    });

    test('the library with a meeting row, hovered', async ({ page }) => {
      await open(page, { meetingConsent: '1', library: '1' });
      await press(page, 'New', 'Record meeting', 'Done');
      await page.locator('#library li').first().hover();
      await expect(page.locator('#library .entry-kind')).toHaveCount(1);
      await expectNoViolations(page);
    });

    test('session unreadable', async ({ page }) => {
      await open(page, { fail: 'dictation_state' });
      await expect(page.getByRole('button', { name: 'Try again' })).toBeVisible();
      await expectNoViolations(page);
    });
  });
}
