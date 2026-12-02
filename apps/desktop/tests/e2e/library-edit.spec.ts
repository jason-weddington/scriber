import type { Page } from '@playwright/test';

import { expect, test } from './fixtures';

import { button, hold, open, press, release } from './helpers';

// What a shown library entry offers besides Copy: its name as the heading,
// renamed with the pencil (or a double-click); Export… (a save panel, then
// the core writes Markdown); Reveal in Finder; and Move to Trash, by its
// button or ⌘⌫. And the drawer's search, which lists only the entries whose
// summary or transcript holds what is typed. The mock answers like the core
// (src/lib/mock.ts): preloaded entry k is summarized "Preloaded recording
// number k." with the transcript "This is preloaded recording number k.".

test.use({ timezoneId: 'UTC' });

test.beforeEach(async ({ page }) => {
  await page.clock.setFixedTime(Date.UTC(2026, 9, 26, 14, 3, 9));
});

function rows(page: Page) {
  return page.locator('#library li');
}

function heading(page: Page) {
  return page.getByRole('main').getByRole('heading', { level: 2 });
}

function confirmation(page: Page) {
  return page.getByRole('dialog', { name: 'Move this recording to the Trash?' });
}

function search(page: Page) {
  return page.getByRole('searchbox', { name: 'Search recordings' });
}

function nameField(page: Page) {
  return page.getByRole('textbox', { name: 'Name' });
}

function mainButton(page: Page, name: string) {
  return page.getByRole('main').getByRole('button', { name, exact: true });
}

async function acts(page: Page): Promise<string[]> {
  return page.evaluate(() => [...(window.__mockBridge?.acts ?? [])]);
}

async function show(page: Page, row = 0): Promise<void> {
  await rows(page).nth(row).getByRole('button').first().click();
  await expect(page.getByRole('textbox', { name: 'Transcript' })).toHaveValue(/^This is preloaded/);
}

/** The computed value of CSS custom property `name` on <html>. */
async function cssVar(page: Page, name: string): Promise<string> {
  return page.evaluate((n) => {
    const probe = document.createElement('span');
    probe.style.color = `var(${n})`;
    document.body.append(probe);
    const color = getComputedStyle(probe).color;
    probe.remove();
    return color;
  }, name);
}

/** Sends ⌘⌫ to `target` (focused first) and answers whether the window cancelled its default. */
async function metaBackspaceIn(target: ReturnType<Page['locator']>): Promise<boolean> {
  return target.evaluate((e) => {
    (e as HTMLElement).focus();
    const press = new KeyboardEvent('keydown', { key: 'Backspace', metaKey: true, bubbles: true, cancelable: true });
    e.dispatchEvent(press);
    return press.defaultPrevented;
  });
}

// ---- the trash button and ⌘⌫ ---------------------------------------------------

test("the shown entry's trash button is a visible icon button with its shortcut", async ({ page }) => {
  await open(page, { library: '2' });
  await show(page);
  const trash = mainButton(page, 'Move to Trash');
  await expect(trash).toHaveAttribute('title', 'Move to Trash (⌘⌫)');
  await expect(trash).toHaveAttribute('aria-keyshortcuts', 'Meta+Backspace');
  await expect(trash).toHaveCSS('opacity', '1');
  await expect(trash).toHaveCSS('border-top-width', '1px');
  await expect(trash).not.toHaveCSS('border-top-color', 'rgba(0, 0, 0, 0)');
  await expect(trash.locator('svg')).toHaveAttribute('width', '16');
  await expect(trash).toHaveCSS('width', '28px');
  await trash.hover();
  await expect(trash).toHaveCSS('color', await cssVar(page, '--error'));
  await trash.click();
  const destructive = confirmation(page).getByRole('button', { name: 'Move to Trash' });
  await expect(destructive.locator('svg')).toHaveAttribute('width', '16');
  await expect(destructive).toHaveText('Move to Trash');
  // The rows' buttons stay small.
  await page.keyboard.press('Escape');
  await expect(rows(page).first().getByRole('button', { name: 'Move to Trash' }).locator('svg')).toHaveAttribute('width', '14');
});

test('⌘⌫ asks to move the shown entry to the Trash', async ({ page }) => {
  await open(page, { library: '2' });
  await show(page, 1);
  await page.keyboard.press('Meta+Backspace');
  await expect(confirmation(page)).toContainText('“Preloaded recording number 2.” goes to the Trash');
  await expect(confirmation(page).getByRole('button', { name: 'Cancel' })).toBeFocused();
  // Nothing acts while the confirmation is open: not ⌘⌫ again, not ⌘N.
  await page.keyboard.press('Meta+Backspace');
  await page.keyboard.press('Meta+n');
  await expect(confirmation(page)).toBeVisible();
  await expect(heading(page)).toHaveText('Preloaded recording number 2.');
  await confirmation(page).getByRole('button', { name: 'Move to Trash' }).click();
  await expect(heading(page)).toHaveCount(0);
  await expect(rows(page)).toHaveCount(1);
  expect(await acts(page)).toEqual(['deleteEntry']);
});

test('⌘⌫ works from the read-only transcript, not from a field that types', async ({ page }) => {
  await open(page, { library: '2' });
  await show(page);
  await page.getByRole('textbox', { name: 'Transcript' }).focus();
  await page.keyboard.press('Meta+Backspace');
  await expect(confirmation(page)).toBeVisible();
  await page.keyboard.press('Escape');
  await expect(confirmation(page)).toBeHidden();
  // In a field that types, ⌘⌫ keeps its editing meaning: the window leaves it alone.
  await search(page).fill('number');
  expect(await metaBackspaceIn(search(page)), 'search field: not cancelled').toBe(false);
  await mainButton(page, 'Rename').click();
  await expect(nameField(page)).toBeFocused();
  expect(await metaBackspaceIn(nameField(page)), 'name field: not cancelled').toBe(false);
  await expect(confirmation(page)).toBeHidden();
  await page.getByRole('textbox', { name: 'Transcript' }).focus();
  expect(await metaBackspaceIn(page.getByRole('textbox', { name: 'Transcript' })), 'read-only transcript: handled').toBe(true);
  await page.keyboard.press('Escape');
  await expect(confirmation(page)).toBeHidden();
  await page.evaluate(() => {
    const div = document.createElement('div');
    div.contentEditable = 'true';
    div.className = 'probe';
    document.querySelector('main')?.append(div);
  });
  expect(await metaBackspaceIn(page.locator('main .probe')), 'contenteditable: not cancelled').toBe(false);
  await expect(confirmation(page)).toBeHidden();
});

test('⌘⌫ does nothing on auto-repeat, with no entry shown, or with Settings open', async ({ page }) => {
  await open(page, { library: '1' });
  await page.keyboard.press('Meta+Backspace');
  await expect(confirmation(page)).toBeHidden();
  await show(page);
  await page.evaluate(() => {
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Backspace', metaKey: true, repeat: true, bubbles: true, cancelable: true }));
  });
  await expect(confirmation(page)).toBeHidden();
  await button(page, 'Settings').click();
  await expect(page.getByRole('dialog', { name: 'Settings' })).toBeVisible();
  await page.keyboard.press('Meta+Backspace');
  await expect(confirmation(page)).toBeHidden();
});

test('⌘⌫ waits while a move is in flight', async ({ page }) => {
  await open(page, { library: '2' });
  await show(page);
  await hold(page, 'dictation_act');
  await rows(page).nth(1).getByRole('button', { name: 'Move to Trash' }).click();
  await confirmation(page).getByRole('button', { name: 'Move to Trash' }).click();
  await expect(confirmation(page).getByRole('button', { name: 'Cancel' })).toBeDisabled();
  await release(page, 'dictation_act');
  await expect(confirmation(page)).toBeHidden();
  await hold(page, 'dictation_act');
  await mainButton(page, 'Move to Trash').click();
  await confirmation(page).getByRole('button', { name: 'Move to Trash' }).click();
  await expect(mainButton(page, 'Move to Trash')).toBeDisabled();
  await release(page, 'dictation_act');
  await expect(heading(page)).toHaveCount(0);
  expect(await acts(page)).toEqual(['deleteEntry', 'deleteEntry']);
});

// ---- search --------------------------------------------------------------------

test('search filters by summary and transcript as you type, any case, grouped by day', async ({ page }) => {
  await open(page, { library: '12' });
  await expect(rows(page)).toHaveCount(12);
  await expect(search(page)).toHaveAttribute('placeholder', 'Search recordings');
  await search(page).fill('NUMBER 12.');
  await expect(rows(page)).toHaveCount(1);
  await expect(rows(page).locator('.entry-summary')).toHaveText(['Preloaded recording number 12.']);
  await expect(page.locator('#library .day')).toHaveText(['Today']);
  await search(page).fill('this is preloaded recording number 3.');
  await expect(rows(page).locator('.entry-summary')).toHaveText(['Preloaded recording number 3.']);
  await search(page).fill('number 1');
  await expect(rows(page).locator('.entry-summary')).toHaveText([
    'Preloaded recording number 1.',
    'Preloaded recording number 10.',
    'Preloaded recording number 11.',
    'Preloaded recording number 12.',
  ]);
  await search(page).fill('nowhere at all');
  await expect(rows(page)).toHaveCount(0);
  await expect(page.locator('#library')).toContainText('No recordings match.');
  await expect(page.locator('#library')).not.toContainText('No recordings yet.');
  await search(page).press('Escape');
  await expect(search(page)).toHaveValue('');
  await expect(rows(page)).toHaveCount(12);
  await expect(page.locator('#library')).not.toContainText('No recordings match.');
  await search(page).fill('   ');
  await expect(rows(page)).toHaveCount(12);
});

test('an empty library says so, whatever the search', async ({ page }) => {
  await open(page);
  await search(page).fill('x');
  await expect(page.locator('#library')).toContainText('No recordings yet.');
  await expect(page.locator('#library')).not.toContainText('No recordings match.');
});

test('the search is applied again when the library changes, and the shown entry keeps its name', async ({ page }) => {
  await open(page, { library: '3' });
  await show(page);
  await search(page).fill('number 2');
  await expect(rows(page)).toHaveCount(1);
  await rows(page).first().getByRole('button', { name: 'Move to Trash' }).click();
  await confirmation(page).getByRole('button', { name: 'Move to Trash' }).click();
  await expect(page.locator('#library')).toContainText('No recordings match.');
  await expect(heading(page)).toHaveText('Preloaded recording number 1.');
  await search(page).fill('');
  await expect(rows(page)).toHaveCount(2);
});

test('only the latest search is kept', async ({ page }) => {
  await open(page, { library: '2' });
  await page.evaluate(() => {
    window.__mockBridge?.hold('library_list');
  });
  await search(page).fill('number 1');
  await search(page).fill('number 2');
  await page.evaluate(() => {
    window.__mockBridge?.release('library_list');
  });
  await expect(rows(page).locator('.entry-summary')).toHaveText(['Preloaded recording number 2.']);
});

test('a search that cannot be listed says why in the drawer', async ({ page }) => {
  await open(page, { library: '2', fail: 'library_list' });
  await expect(page.locator('#library').getByRole('alert')).toHaveText('Could not read the library: Mock failure: library_list');
  await search(page).fill('number');
  await expect(page.locator('#library').getByRole('alert')).toHaveText('Could not read the library: Mock failure: library_list');
});

test('Escape in an empty search field does nothing', async ({ page }) => {
  await open(page, { library: '1' });
  await search(page).focus();
  await search(page).press('Escape');
  await expect(search(page)).toHaveValue('');
  await expect(rows(page)).toHaveCount(1);
});

// ---- rename ----------------------------------------------------------------------

test('the pencil renames the shown entry: Return saves, and the drawer relists', async ({ page }) => {
  await open(page, { library: '2' });
  await show(page);
  await expect(heading(page)).toHaveText('Preloaded recording number 1.');
  await expect(page.locator('.entry-when')).toHaveText('2026-10-26 09:00:00');
  await mainButton(page, 'Rename').click();
  await expect(nameField(page)).toBeFocused();
  await expect(nameField(page)).toHaveValue('Preloaded recording number 1.');
  expect(await nameField(page).evaluate((e: HTMLInputElement) => [e.selectionStart, e.selectionEnd])).toEqual([0, 29]);
  await nameField(page).fill('  Board\tnotes ');
  await nameField(page).press('Enter');
  await expect(nameField(page)).toHaveCount(0);
  await expect(heading(page)).toHaveText('Board notes');
  await expect(rows(page).first().locator('.entry-summary')).toHaveText('Board notes');
  expect(await acts(page)).toEqual(['renameEntry']);
  await search(page).fill('board');
  await expect(rows(page)).toHaveCount(1);
});

test('a double-click on the name renames too, and Escape or leaving the field keeps it', async ({ page }) => {
  await open(page, { library: '1' });
  await show(page);
  await heading(page).dblclick();
  await expect(nameField(page)).toBeFocused();
  await nameField(page).fill('Other');
  await nameField(page).press('Escape');
  await expect(nameField(page)).toHaveCount(0);
  await expect(heading(page)).toHaveText('Preloaded recording number 1.');
  await mainButton(page, 'Rename').click();
  await nameField(page).fill('Other');
  await page.getByRole('textbox', { name: 'Transcript' }).click();
  await expect(nameField(page)).toHaveCount(0);
  await expect(heading(page)).toHaveText('Preloaded recording number 1.');
  expect(await acts(page)).toEqual([]);
});

test('a blank name is refused with the core sentence and the field stays', async ({ page }) => {
  await open(page, { library: '1' });
  await show(page);
  await mainButton(page, 'Rename').click();
  await nameField(page).fill('   ');
  await nameField(page).press('Enter');
  await expect(page.getByRole('main').getByRole('alert')).toHaveText('A recording needs a name.');
  await expect(nameField(page)).toBeFocused();
  await nameField(page).fill('Fine');
  await nameField(page).press('Enter');
  await expect(heading(page)).toHaveText('Fine');
  await expect(page.getByRole('main').getByRole('alert')).toHaveCount(0);
});

test('a rename in flight holds the field: Return and Escape wait', async ({ page }) => {
  await open(page, { library: '1' });
  await show(page);
  await mainButton(page, 'Rename').click();
  await nameField(page).fill('Held');
  await hold(page, 'dictation_act');
  await nameField(page).press('Enter');
  await expect(nameField(page)).toHaveAttribute('readonly', '');
  await nameField(page).press('Enter');
  await nameField(page).press('Escape');
  await expect(nameField(page)).toBeVisible();
  await release(page, 'dictation_act');
  await expect(heading(page)).toHaveText('Held');
  expect(await acts(page)).toEqual(['renameEntry']);
});

test('Return while composing text does not save', async ({ page }) => {
  await open(page, { library: '1' });
  await show(page);
  await mainButton(page, 'Rename').click();
  await nameField(page).evaluate((e) => {
    e.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', isComposing: true, bubbles: true, cancelable: true }));
  });
  await expect(nameField(page)).toBeVisible();
  await nameField(page).press('a');
  await expect(nameField(page)).toBeVisible();
  expect(await acts(page)).toEqual([]);
});

test('a rename that fails says why, and showing another entry closes the field', async ({ page }) => {
  await open(page, { library: '2', fail: 'renameEntry' });
  await show(page);
  await mainButton(page, 'Rename').click();
  await nameField(page).fill('Nope');
  await nameField(page).press('Enter');
  await expect(page.getByRole('main').getByRole('alert')).toHaveText('Mock failure: renameEntry');
  await expect(nameField(page)).toHaveValue('Nope');
  await show(page, 1);
  await expect(nameField(page)).toHaveCount(0);
  await expect(heading(page)).toHaveText('Preloaded recording number 2.');
});

test('a renamed entry keeps its name when its summary lands later', async ({ page }) => {
  await open(page, { hold: 'summarize' });
  await press(page, 'New', 'Record', 'Done');
  await expect(rows(page)).toHaveCount(1);
  await rows(page).first().getByRole('button').first().click();
  await mainButton(page, 'Rename').click();
  await nameField(page).fill('My note');
  await nameField(page).press('Enter');
  await expect(heading(page)).toHaveText('My note');
  await release(page, 'summarize');
  await expect(rows(page).first().locator('.entry-summary')).toHaveText('My note');
  await expect(heading(page)).toHaveText('My note');
});

// ---- export and reveal -------------------------------------------------------------

test('Export… saves the Markdown where the save panel says and says so', async ({ page }) => {
  await open(page, { library: '1' });
  await show(page);
  await mainButton(page, 'Export…').click();
  await expect(page.locator('.entry-status')).toHaveText('Exported to Preloaded recording number 1.md.');
  const got = await page.evaluate(() => ({
    panels: [...(window.__mockBridge?.exportPanels ?? [])],
    exported: [...(window.__mockBridge?.exported ?? [])],
  }));
  expect(got).toEqual({
    panels: ['Preloaded recording number 1.md'],
    exported: [{ path: '/mock/Documents/Preloaded recording number 1.md', markdown: '# Preloaded recording number 1.\n\nThis is preloaded recording number 1.\n' }],
  });
  await expect(page.locator('.entry-status')).toHaveText('', { timeout: 6000 });
});

test('a cancelled save panel exports nothing', async ({ page }) => {
  await open(page, { library: '1', save: 'cancel' });
  await show(page);
  await mainButton(page, 'Export…').click();
  await expect.poll(() => page.evaluate(() => window.__mockBridge?.exportPanels.length)).toBe(1);
  expect(await acts(page)).toEqual([]);
  await expect(page.locator('.entry-status')).toHaveText('');
});

test('Export… waits while its save panel is open, and a failed export says why', async ({ page }) => {
  await open(page, { library: '1', fail: 'exportEntry', hold: 'save_panel' });
  await show(page);
  await mainButton(page, 'Export…').click();
  await expect(mainButton(page, 'Export…')).toBeDisabled();
  await release(page, 'save_panel');
  await expect(page.getByRole('main').getByRole('alert')).toHaveText('Mock failure: exportEntry');
  await expect(mainButton(page, 'Export…')).toBeEnabled();
});

test('Export… waits for the transcript', async ({ page }) => {
  await open(page, { library: '1', hold: 'library_get' });
  await rows(page).first().getByRole('button').first().click();
  await expect(mainButton(page, 'Export…')).toBeDisabled();
  await release(page, 'library_get');
  await expect(mainButton(page, 'Export…')).toBeEnabled();
});

test('Reveal in Finder shows the entry folder, and every action has its tooltip', async ({ page }) => {
  await open(page, { library: '2' });
  await show(page, 1);
  await mainButton(page, 'Reveal in Finder').click();
  await expect.poll(() => page.evaluate(() => [...(window.__mockBridge?.revealed ?? [])])).toEqual(['library/20261026-085900']);
  await expect(page.getByRole('main').getByRole('alert')).toHaveCount(0);
  await expect(mainButton(page, 'Reveal in Finder')).toHaveAttribute('title', 'Reveal in Finder');
  await expect(mainButton(page, 'Export…')).toHaveAttribute('title', 'Export…');
  await expect(mainButton(page, 'Rename')).toHaveAttribute('title', 'Rename');
});

test('a reveal that fails says why in the pane', async ({ page }) => {
  await open(page, { library: '1', fail: 'revealEntry' });
  await show(page);
  await mainButton(page, 'Reveal in Finder').click();
  await expect(page.getByRole('main').getByRole('alert')).toHaveText('Mock failure: revealEntry');
  await mainButton(page, 'Export…').click();
  await expect(page.getByRole('main').getByRole('alert')).toHaveCount(0);
  await expect(page.locator('.entry-status')).toHaveText('Exported to Preloaded recording number 1.md.');
});
