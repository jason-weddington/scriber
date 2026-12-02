import type { Page } from '@playwright/test';

import { expect, test } from './fixtures';

import { button, expectEveryItemReachable, expectNoShift, nextFrame, open } from './helpers';

// The vocabulary editor: Settings' "Manage vocabulary…" and "Manage learned
// vocabulary…" open a modal list of that file's terms, read and changed by the
// core (here the mock: ?terms=some is a hand-edited glossary with a comment, a
// blank line and a spoken form, and two learned terms; ?terms=many is 40 each;
// ?termSave=fail makes every write fail).

function settings(page: Page) {
  return page.getByRole('dialog', { name: 'Settings' });
}

function editor(page: Page, name = 'Vocabulary') {
  return page.getByRole('dialog', { name, exact: true });
}

function rows(page: Page, name = 'Vocabulary') {
  return editor(page, name).getByRole('listitem');
}

function filter(page: Page, name = 'Vocabulary') {
  return editor(page, name).getByRole('textbox', { name: 'Filter terms' });
}

function newTerm(page: Page, name = 'Vocabulary') {
  return editor(page, name).getByRole('textbox', { name: 'New term' });
}

function spokenAs(page: Page) {
  return editor(page).getByRole('textbox', { name: 'Spoken as (optional)' });
}

async function acts(page: Page): Promise<string[]> {
  return page.evaluate(() => [...(window.__mockBridge?.acts ?? [])]);
}

/** Opens Settings, then the editor on the glossary (or, with `learned`, the learned list). */
async function manage(page: Page, params: Record<string, string>, learned = false): Promise<void> {
  await open(page, params);
  await button(page, 'Settings').click();
  await expect(settings(page)).toBeVisible();
  await button(page, learned ? 'Manage learned vocabulary…' : 'Manage vocabulary…').click();
  await expect(editor(page, learned ? 'Learned vocabulary' : 'Vocabulary')).toBeVisible();
}

test('Manage vocabulary lists the glossary in a modal over Settings, the filter focused', async ({ page }) => {
  await manage(page, { terms: 'some' });
  await expect(rows(page)).toHaveText(['Tauri', 'SQL said “sequel”', 'Scriber']);
  await expect(filter(page)).toBeFocused();
  expect(await editor(page).evaluate((d) => d.matches(':modal')), 'modal').toBe(true);
  await expect(settings(page), 'Settings stays open underneath').toBeVisible();
  await expect(rows(page).first().getByRole('button', { name: 'Remove Tauri' })).toHaveAttribute('title', 'Remove');
  await expect(editor(page).getByRole('button', { name: /^Move to vocabulary/ }), 'only for learned terms').toHaveCount(0);
  expect((await acts(page)).at(-1)).toBe('openVocabulary');
});

test('the filter narrows by term or spoken form, and says when nothing matches, without moving the form', async ({ page }) => {
  await manage(page, { terms: 'some' });
  const form = editor(page).locator('form');
  await expectNoShift(page, form, async () => {
    await filter(page).fill('SCRI');
    await expect(rows(page)).toHaveText(['Scriber']);
    await filter(page).fill('seq');
    await expect(rows(page)).toHaveText(['SQL said “sequel”']);
    await filter(page).fill(' zzz ');
    await expect(rows(page)).toHaveCount(0);
    await expect(editor(page).getByText('No terms match “zzz”.')).toBeVisible();
  });
  await filter(page).fill('');
  await expect(rows(page)).toHaveCount(3);
});

test('Add term appends it with its spoken form and clears the fields', async ({ page }) => {
  await manage(page, { terms: 'some' });
  await newTerm(page).fill(' Zed ');
  await spokenAs(page).fill('zedd');
  await expectNoShift(page, editor(page).locator('.status-row'), async () => {
    await button(page, 'Add term').click();
    await expect(rows(page).last()).toHaveText('Zed said “zedd”');
  });
  await expect(newTerm(page)).toHaveValue('');
  await expect(spokenAs(page)).toHaveValue('');
  await expect(newTerm(page)).toBeFocused();
  await newTerm(page).fill('Yak');
  await newTerm(page).press('Enter');
  await expect(rows(page).last()).toHaveText('Yak');
});

test("the core's refusal is the editor's alert, and the typed term stays", async ({ page }) => {
  await manage(page, { terms: 'some' });
  await newTerm(page).fill('tauri');
  await button(page, 'Add term').click();
  await expect(editor(page).getByRole('alert')).toHaveText('That term is already in the vocabulary.');
  await expect(newTerm(page)).toHaveValue('tauri');
  await newTerm(page).fill('Kit');
  await button(page, 'Add term').click();
  await expect(editor(page).getByRole('alert')).toHaveCount(0);
});

test('Remove takes the term out and the focus goes to the filter', async ({ page }) => {
  await manage(page, { terms: 'some' });
  await rows(page).nth(1).getByRole('button', { name: 'Remove SQL' }).click();
  await expect(rows(page)).toHaveText(['Tauri', 'Scriber']);
  await expect(filter(page)).toBeFocused();
});

test('Escape closes the editor, Settings stays and the focus returns to Manage', async ({ page }) => {
  await manage(page, { terms: 'some' });
  await page.keyboard.press('Escape');
  await expect(editor(page)).toBeHidden();
  await expect(settings(page)).toBeVisible();
  await expect(button(page, 'Manage vocabulary…')).toBeFocused();
  await expect.poll(async () => (await acts(page)).at(-1)).toBe('closeVocabulary');
  await button(page, 'Manage vocabulary…').click();
  await expect(filter(page), 'opened again, empty').toHaveValue('');
  await editor(page).getByRole('button', { name: 'Close' }).click();
  await expect(editor(page)).toBeHidden();
  await expect(button(page, 'Manage vocabulary…')).toBeFocused();
});

test('the learned list has no spoken form, and Move to vocabulary promotes a term', async ({ page }) => {
  await manage(page, { terms: 'some' }, true);
  const learned = 'Learned vocabulary';
  await expect(rows(page, learned)).toHaveText([/^tightbeam/, /^Vortac/]);
  await expect(editor(page, learned).getByRole('textbox', { name: 'Spoken as (optional)' })).toHaveCount(0);
  await newTerm(page, learned).fill('Kit');
  await button(page, 'Add term').click();
  await expect(rows(page, learned).first()).toContainText('Kit');
  await button(page, 'Move to vocabulary: tightbeam').click();
  await expect(rows(page, learned)).toHaveCount(2);
  await expect(filter(page, learned)).toBeFocused();
  await rows(page, learned).first().getByRole('button', { name: 'Remove Kit' }).click();
  await expect(rows(page, learned)).toHaveText([/^Vortac/]);
  await page.keyboard.press('Escape');
  await expect(button(page, 'Manage learned vocabulary…')).toBeFocused();
  await button(page, 'Manage vocabulary…').click();
  await expect(rows(page).last()).toHaveText('tightbeam');
});

test('a write that fails says why in the editor', async ({ page }) => {
  await manage(page, { terms: 'some', termSave: 'fail' });
  await rows(page).first().getByRole('button', { name: 'Remove Tauri' }).click();
  await expect(editor(page).getByRole('alert')).toHaveText('Could not save the vocabulary: read-only volume');
  await expect(rows(page)).toHaveCount(3);
});

test('an empty list says so', async ({ page }) => {
  await manage(page, {});
  await expect(editor(page).getByText('No terms yet.')).toBeVisible();
  await expect(editor(page).getByRole('list')).toHaveCount(0);
});

test('a long list scrolls inside the editor, every term reachable', async ({ page }) => {
  await manage(page, { terms: 'many' });
  await expectEveryItemReachable(rows(page));
  await page.keyboard.press('Escape');
  await button(page, 'Manage learned vocabulary…').click();
  await expectEveryItemReachable(rows(page, 'Learned vocabulary'));
});

test('a failed open is the editor alert, and a failed close is the Settings alert', async ({ page }) => {
  await open(page, { terms: 'some' });
  await page.evaluate(() => {
    window.__mockBridge?.setFailing('openVocabulary');
  });
  await button(page, 'Settings').click();
  await button(page, 'Manage vocabulary…').click();
  await expect(editor(page).getByRole('alert')).toHaveText('Mock failure: openVocabulary');
  await page.evaluate(() => {
    window.__mockBridge?.setFailing('closeVocabulary');
  });
  await page.keyboard.press('Escape');
  await nextFrame(page);
  await expect(settings(page).getByRole('alert')).toHaveText('Mock failure: closeVocabulary');
});
