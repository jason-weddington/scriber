import type { Page } from '@playwright/test';

import { expect, test } from './fixtures';

import { button, copied, expectNoShift, hold, nextFrame, open, press, release, status } from './helpers';

// Let Chromium render the explicit scrollbars used by the card geometry test.
test.use({ launchOptions: { ignoreDefaultArgs: ['--hide-scrollbars'] } });

// The settings panel's vocabulary file: its file name (the default one in the
// data folder until another is picked), Browse… (the native open panel,
// answered by the mock's ?pick=) and Open in Text Editor; then the copy-sound
// switch, which plays Pop when the transcript lands on the clipboard; then the
// post-processing switch, which cleans up each transcript with the local model;
// and the two model dropdowns, filled from the installed Ollama models each
// time the panel opens.

const DEFAULT = '/mock/data/vocabulary.txt';
const PICKED = '/mock/Documents/terms.txt';
const DEFAULT_NAME = 'vocabulary.txt';
const PICKED_NAME = 'terms.txt';
const DEFAULT_LEARNED = '/mock/data/learned.txt';
const DEFAULT_LEARNED_NAME = 'learned.txt';
const DEFAULT_MODEL = '/mock/data/models';
const DEFAULT_MODEL_NAME = 'models';
const PICKED_MODEL = '/mock/Models';

function vocabularyGroup(page: Page) {
  return page.getByRole('group', { name: 'Vocabulary file', exact: true });
}

function path(page: Page) {
  return vocabularyGroup(page).getByRole('textbox', { name: 'Vocabulary file', exact: true });
}

function browse(page: Page) {
  return vocabularyGroup(page).getByRole('button', { name: 'Browse…' });
}

function editor(page: Page) {
  return vocabularyGroup(page).getByRole('button', { name: 'Open in Text Editor' });
}

function learnedGroup(page: Page) {
  return page.getByRole('group', { name: 'Learned vocabulary file', exact: true });
}

function learnedPath(page: Page) {
  return learnedGroup(page).getByRole('textbox', { name: 'Learned vocabulary file', exact: true });
}

function learnedBrowse(page: Page) {
  return learnedGroup(page).getByRole('button', { name: 'Browse…' });
}

function learnedEditor(page: Page) {
  return learnedGroup(page).getByRole('button', { name: 'Open in Text Editor' });
}

function modelGroup(page: Page) {
  return page.getByRole('group', { name: 'Speech model folder', exact: true });
}

function modelPath(page: Page) {
  return modelGroup(page).getByRole('textbox', { name: 'Speech model folder', exact: true });
}

function modelBrowse(page: Page) {
  return modelGroup(page).getByRole('button', { name: 'Browse…' });
}

function alert(page: Page) {
  return page.getByRole('dialog', { name: 'Settings' }).getByRole('alert');
}

/** Every settings_set call the mock received. */
async function saved(page: Page): Promise<unknown[]> {
  return page.evaluate(() => [...(window.__mockBridge?.saved ?? [])]);
}

async function opened(page: Page): Promise<string[]> {
  return page.evaluate(() => [...(window.__mockBridge?.opened ?? [])]);
}

async function openSettings(page: Page, params: Record<string, string> = {}): Promise<void> {
  await open(page, params);
  await button(page, 'Settings').click();
  await expect(path(page)).toBeVisible();
}

test("the vocabulary file shows the default file's name at launch", async ({ page }) => {
  await openSettings(page);
  await expect(path(page)).toHaveValue(DEFAULT_NAME);
  await expect(path(page)).toHaveAttribute('readonly', '');
  await expect(path(page)).toHaveAttribute('title', DEFAULT);
  await expect(path(page)).toHaveAccessibleDescription(DEFAULT);
  await expect(vocabularyGroup(page)).toBeVisible();
});

test("the learned vocabulary file shows the default file's name at launch", async ({ page }) => {
  await openSettings(page);
  await expect(learnedPath(page)).toHaveValue(DEFAULT_LEARNED_NAME);
  await expect(learnedPath(page)).toHaveAttribute('readonly', '');
  await expect(learnedPath(page)).toHaveAttribute('title', DEFAULT_LEARNED);
  await expect(learnedPath(page)).toHaveAccessibleDescription(DEFAULT_LEARNED);
  await expect(learnedGroup(page)).toBeVisible();
});

test('Browse picks another file and saves it', async ({ page }) => {
  await openSettings(page, { pick: PICKED });
  await browse(page).click();
  await expect(path(page)).toHaveValue(PICKED_NAME);
  await expect(path(page)).toHaveAttribute('title', PICKED);
  expect(await page.evaluate(() => [...(window.__mockBridge?.browsed ?? [])]), 'the panel starts at the current file').toEqual([DEFAULT]);
  await expect.poll(async () => (await saved(page)).at(-1)).toEqual({ summaries: true, libraryOpen: true, vocabulary: PICKED, cleanup: false, summaryModel: '', cleanupModel: '', libraryWidth: 220, inputDevice: '', silenceSplitMs: 0, keepSegments: false, learnedVocabulary: DEFAULT_LEARNED, modelFolder: DEFAULT_MODEL, toggleShortcut: 'Opt+Cmd+D', pauseShortcut: 'Opt+Cmd+P', copySound: true, copyNotification: true, speechModel: '', autoCheckUpdates: false, autoPaste: false });
  await expect(alert(page)).toHaveCount(0);
});

test('a cancelled Browse changes nothing', async ({ page }) => {
  await openSettings(page, { pick: 'cancel' });
  await browse(page).click();
  await editor(page).click();
  await expect.poll(() => opened(page)).toEqual([DEFAULT]);
  await expect(path(page)).toHaveValue(DEFAULT_NAME);
  expect(await saved(page)).toEqual([]);
});

test('an open panel that fails says why and saves nothing', async ({ page }) => {
  await openSettings(page, { fail: 'pick_vocabulary_file' });
  await browse(page).click();
  await expect(alert(page)).toHaveText('Mock failure: pick_vocabulary_file');
  await expect(path(page)).toHaveValue(DEFAULT_NAME);
  expect(await saved(page)).toEqual([]);
});

test('a picked file that cannot be saved stays on screen and says why', async ({ page }) => {
  await openSettings(page, { fail: 'settings_set', pick: PICKED });
  await browse(page).click();
  await expect(alert(page)).toHaveText('Mock failure: settings_set');
  await expect(path(page)).toHaveValue(PICKED_NAME);
});

test('Open in Text Editor opens the vocabulary file', async ({ page }) => {
  await openSettings(page);
  await editor(page).click();
  await expect.poll(() => opened(page)).toEqual([DEFAULT]);
  await expect(alert(page)).toHaveCount(0);
});

test('a text editor that fails says why', async ({ page }) => {
  await openSettings(page, { fail: 'vocabulary_open' });
  await editor(page).click();
  await expect(alert(page)).toHaveText('Could not open the vocabulary file: no text editor.');
  await expect(alert(page)).toHaveCSS('font-size', '12px');
  expect(await opened(page)).toEqual([]);
});

test('Browse picks another learned vocabulary file and saves it', async ({ page }) => {
  await openSettings(page, { pick: PICKED });
  await learnedBrowse(page).click();
  await expect(learnedPath(page)).toHaveValue(PICKED_NAME);
  await expect(learnedPath(page)).toHaveAttribute('title', PICKED);
  expect(await page.evaluate(() => [...(window.__mockBridge?.browsed ?? [])]), 'the panel starts at the current learned file').toEqual([DEFAULT_LEARNED]);
  await expect.poll(async () => (await saved(page)).at(-1)).toEqual({ summaries: true, libraryOpen: true, vocabulary: DEFAULT, cleanup: false, summaryModel: '', cleanupModel: '', libraryWidth: 220, inputDevice: '', silenceSplitMs: 0, keepSegments: false, learnedVocabulary: PICKED, modelFolder: DEFAULT_MODEL, toggleShortcut: 'Opt+Cmd+D', pauseShortcut: 'Opt+Cmd+P', copySound: true, copyNotification: true, speechModel: '', autoCheckUpdates: false, autoPaste: false });
  await expect(alert(page)).toHaveCount(0);
});

test('Open in Text Editor opens the learned vocabulary file', async ({ page }) => {
  await openSettings(page);
  await learnedEditor(page).click();
  await expect.poll(() => opened(page)).toEqual([DEFAULT_LEARNED]);
  await expect(alert(page)).toHaveCount(0);
});

test('a text editor that fails on the learned vocabulary file says why', async ({ page }) => {
  await openSettings(page, { fail: 'learned_vocabulary_open' });
  await learnedEditor(page).click();
  await expect(alert(page)).toHaveText('Could not open the vocabulary file: no text editor.');
  expect(await opened(page)).toEqual([]);
});

test('an open panel that fails for the learned vocabulary file says why and saves nothing', async ({ page }) => {
  await openSettings(page, { fail: 'pick_vocabulary_file' });
  await learnedBrowse(page).click();
  await expect(alert(page)).toHaveText('Mock failure: pick_vocabulary_file');
  await expect(learnedPath(page)).toHaveValue(DEFAULT_LEARNED_NAME);
  expect(await saved(page)).toEqual([]);
});

test('a picked learned file that cannot be saved stays on screen and says why', async ({ page }) => {
  await openSettings(page, { fail: 'settings_set', pick: PICKED });
  await learnedBrowse(page).click();
  await expect(alert(page)).toHaveText('Mock failure: settings_set');
  await expect(learnedPath(page)).toHaveValue(PICKED_NAME);
});

test("the speech model folder shows the default folder's name at launch", async ({ page }) => {
  await openSettings(page);
  await expect(modelPath(page)).toHaveValue(DEFAULT_MODEL_NAME);
  await expect(modelPath(page)).toHaveAttribute('readonly', '');
  await expect(modelPath(page)).toHaveAttribute('title', DEFAULT_MODEL);
  await expect(modelPath(page)).toHaveAccessibleDescription(DEFAULT_MODEL);
  await expect(modelGroup(page)).toBeVisible();
});

test('Browse picks another model folder and saves it', async ({ page }) => {
  await openSettings(page, { picked: PICKED_MODEL });
  await modelBrowse(page).click();
  await expect(modelPath(page)).toHaveValue('Models');
  await expect(modelPath(page)).toHaveAttribute('title', PICKED_MODEL);
  expect(await page.evaluate(() => [...(window.__mockBridge?.browsed ?? [])]), 'the panel starts at the current folder').toEqual([DEFAULT_MODEL]);
  await expect.poll(async () => (await saved(page)).at(-1)).toEqual({ summaries: true, libraryOpen: true, vocabulary: DEFAULT, cleanup: false, summaryModel: '', cleanupModel: '', libraryWidth: 220, inputDevice: '', silenceSplitMs: 0, keepSegments: false, learnedVocabulary: DEFAULT_LEARNED, modelFolder: PICKED_MODEL, toggleShortcut: 'Opt+Cmd+D', pauseShortcut: 'Opt+Cmd+P', copySound: true, copyNotification: true, speechModel: '', autoCheckUpdates: false, autoPaste: false });
  await expect(alert(page)).toHaveCount(0);
});

test('a cancelled model folder Browse changes nothing', async ({ page }) => {
  await openSettings(page, { picked: 'cancel' });
  await modelBrowse(page).click();
  await expect(modelPath(page)).toHaveValue(DEFAULT_MODEL_NAME);
  expect(await saved(page)).toEqual([]);
});

test('a model folder panel that fails says why and saves nothing', async ({ page }) => {
  await openSettings(page, { fail: 'pick_model_folder' });
  await modelBrowse(page).click();
  await expect(alert(page)).toHaveText('Mock failure: pick_model_folder');
  await expect(modelPath(page)).toHaveValue(DEFAULT_MODEL_NAME);
  expect(await saved(page)).toEqual([]);
});

test('a picked model folder that cannot be saved stays on screen and says why', async ({ page }) => {
  await openSettings(page, { fail: 'settings_set', picked: PICKED_MODEL });
  await modelBrowse(page).click();
  await expect(alert(page)).toHaveText('Mock failure: settings_set');
  await expect(modelPath(page)).toHaveValue('Models');
});

test('a model folder saved when the session cannot be re-read says why', async ({ page }) => {
  await openSettings(page, { fail: 'dictation_state', picked: PICKED_MODEL });
  await modelBrowse(page).click();
  await expect(alert(page)).toHaveText('Mock failure: dictation_state');
  await expect(modelPath(page)).toHaveValue('Models');
});

test('a long path never scrolls the window sideways at the minimum size', async ({ page }) => {
  await page.setViewportSize({ width: 520, height: 380 });
  const long = `/${'a'.repeat(195)}.txt`;
  await openSettings(page, { pick: long });
  await browse(page).click();
  await expect(path(page)).toHaveValue(long.slice(1));
  await expect(editor(page)).toBeInViewport();
  await learnedBrowse(page).click();
  await expect(learnedPath(page)).toHaveValue(long.slice(1));
  await expect(learnedEditor(page)).toBeInViewport();
  const fits = await page.evaluate(() => document.documentElement.scrollWidth <= document.documentElement.clientWidth);
  expect(fits, 'no horizontal scroll').toBe(true);
});

function cleanupSwitch(page: Page) {
  return page.getByRole('switch', { name: 'Enable post-processing with local AI (Ollama)' });
}

test('post-processing starts off and turning it on saves it', async ({ page }) => {
  await openSettings(page);
  await expect(cleanupSwitch(page)).not.toBeChecked();
  await cleanupSwitch(page).click();
  await expect(cleanupSwitch(page)).toBeChecked();
  await expect
    .poll(async () => (await saved(page)).at(-1))
    .toEqual({ summaries: true, libraryOpen: true, vocabulary: DEFAULT, cleanup: true, summaryModel: '', cleanupModel: '', libraryWidth: 220, inputDevice: '', silenceSplitMs: 0, keepSegments: false, learnedVocabulary: DEFAULT_LEARNED, modelFolder: DEFAULT_MODEL, toggleShortcut: 'Opt+Cmd+D', pauseShortcut: 'Opt+Cmd+P', copySound: true, copyNotification: true, speechModel: '', autoCheckUpdates: false, autoPaste: false });
  await expect(alert(page)).toHaveCount(0);
});

test('a post-processing switch that cannot be saved says why', async ({ page }) => {
  await openSettings(page, { fail: 'settings_set' });
  await cleanupSwitch(page).click();
  await expect(alert(page)).toHaveText('Mock failure: settings_set');
});

function copySoundSwitch(page: Page) {
  return page.getByRole('switch', { name: 'Play a sound when recording starts and when the transcript is copied' });
}

test('the copy sound starts on and turning it off saves it', async ({ page }) => {
  await openSettings(page);
  await expect(copySoundSwitch(page)).toBeChecked();
  await copySoundSwitch(page).click();
  await expect(copySoundSwitch(page)).not.toBeChecked();
  await expect
    .poll(async () => (await saved(page)).at(-1))
    .toEqual({ summaries: true, libraryOpen: true, vocabulary: DEFAULT, cleanup: false, summaryModel: '', cleanupModel: '', libraryWidth: 220, inputDevice: '', silenceSplitMs: 0, keepSegments: false, learnedVocabulary: DEFAULT_LEARNED, modelFolder: DEFAULT_MODEL, toggleShortcut: 'Opt+Cmd+D', pauseShortcut: 'Opt+Cmd+P', copySound: false, copyNotification: true, speechModel: '', autoCheckUpdates: false, autoPaste: false });
  await expect(alert(page)).toHaveCount(0);
});

test('a copy-sound switch that cannot be saved says why', async ({ page }) => {
  await openSettings(page, { fail: 'settings_set' });
  await copySoundSwitch(page).click();
  await expect(alert(page)).toHaveText('Mock failure: settings_set');
});

test('?copySound=off starts the copy-sound switch unchecked', async ({ page }) => {
  await openSettings(page, { copySound: 'off' });
  await expect(copySoundSwitch(page)).not.toBeChecked();
});

function copiedNotificationSwitch(page: Page) {
  return page.getByRole('switch', { name: 'Show a notification when the transcript is copied', exact: true });
}

test('the copied-notification switch sits directly after the copy-sound switch', async ({ page }) => {
  await openSettings(page);
  const labels = await page.getByRole('dialog', { name: 'Settings' }).locator('label.switch').allInnerTexts();
  const sound = labels.indexOf('Play a sound when recording starts and when the transcript is copied');
  expect(sound).toBeGreaterThanOrEqual(0);
  expect(labels[sound + 1]).toBe('Show a notification when the transcript is copied');
});

test('the copied notification starts on, and off and on again save at once without moving the rows', async ({ page }) => {
  await openSettings(page);
  const row = page.locator('label.switch', { has: copiedNotificationSwitch(page) });
  const soundRow = page.locator('label.switch', { has: copySoundSwitch(page) });
  await expect(copiedNotificationSwitch(page)).toBeChecked();
  for (const on of [false, true]) {
    await expectNoShift(page, soundRow, () =>
      expectNoShift(page, row, async () => {
        await copiedNotificationSwitch(page).click();
        await expect(copiedNotificationSwitch(page)).toBeChecked({ checked: on });
        await expect.poll(async () => (await saved(page)).at(-1)).toMatchObject({ copyNotification: on, copySound: true });
      }),
    );
  }
  await expect(alert(page)).toHaveCount(0);
});

test('a copied-notification switch that cannot be saved says why', async ({ page }) => {
  await openSettings(page, { fail: 'settings_set' });
  await copiedNotificationSwitch(page).click();
  await expect(alert(page)).toHaveText('Mock failure: settings_set');
});

test('?copyNotification=off starts the copied-notification switch unchecked', async ({ page }) => {
  await openSettings(page, { copyNotification: 'off' });
  await expect(copiedNotificationSwitch(page)).not.toBeChecked();
  await expect(copySoundSwitch(page)).toBeChecked();
});

test('an ordinary settings edit preserves an already-true autoCheckUpdates preference', async ({ page }) => {
  await openSettings(page, { autoCheckUpdates: 'on' });
  await expect(cleanupSwitch(page)).not.toBeChecked();
  await cleanupSwitch(page).click();
  await expect(cleanupSwitch(page)).toBeChecked();
  await expect
    .poll(async () => (await saved(page)).at(-1))
    .toEqual({
      summaries: true,
      libraryOpen: true,
      vocabulary: DEFAULT,
      cleanup: true,
      summaryModel: '',
      cleanupModel: '',
      libraryWidth: 220,
      inputDevice: '',
      silenceSplitMs: 0,
      keepSegments: false,
      learnedVocabulary: DEFAULT_LEARNED,
      modelFolder: DEFAULT_MODEL,
      toggleShortcut: 'Opt+Cmd+D',
      pauseShortcut: 'Opt+Cmd+P',
      copySound: true,
      copyNotification: true,
      speechModel: '',
      autoCheckUpdates: true,
      autoPaste: false,
    });
  await expect(alert(page)).toHaveCount(0);
});

test('with post-processing on, the transcript waits for the cleanup', async ({ page }) => {
  await open(page, { cleanup: 'on', cleanupModel: 'gemma3:4b', hold: 'cleanup' });
  await press(page, 'New', 'Record', 'Done');
  await expect(status(page)).toHaveText('Post-processing with local AI…');
  expect(await copied(page)).toEqual([]);
  await release(page, 'cleanup');
  await expect(page.getByRole('textbox', { name: 'Transcript' })).toHaveValue('This is part 1 of the dictation.');
  await expect.poll(() => copied(page)).toEqual(['This is part 1 of the dictation.']);
});

const SAMPLE_MODEL = 'qwen3.8:27b-mlx';
const MODELS = ['gemma3:4b', SAMPLE_MODEL];
const CHOOSE_PLACEHOLDER = 'Choose a model…';
const NO_MODELS_PLACEHOLDER = 'No models installed';
const DOWN_NOTE = 'Local AI needs Ollama. Install or start Ollama, then reopen Settings.';

function summaryModel(page: Page) {
  return page.getByRole('button', { name: 'Title model' });
}

function cleanupModel(page: Page) {
  return page.getByRole('button', { name: 'Post-processing model' });
}

function summarySwitch(page: Page) {
  return page.getByRole('switch', { name: 'Generate library titles with local AI (Ollama)' });
}

async function readDropdownOptions(
  page: Page,
  trigger: ReturnType<typeof summaryModel>,
  label: string,
): Promise<{ texts: string[]; selected: string[] }> {
  await trigger.scrollIntoViewIfNeeded();
  await expect(trigger).toHaveAttribute('aria-haspopup', 'listbox');
  await expect(trigger).toHaveAttribute('aria-expanded', 'false');
  await trigger.click();
  await expect(trigger).toHaveAttribute('aria-expanded', 'true');
  const controls = await trigger.getAttribute('aria-controls');
  expect(controls).toBeTruthy();
  const listbox = page.getByRole('listbox', { name: label });
  await expect(listbox).toBeVisible();
  await expect(listbox).toHaveAttribute('id', controls ?? '');
  const texts = await listbox.locator('[role="option"] .dropdown-text').allTextContents();
  const selected = await listbox.locator('[role="option"][aria-selected="true"] .dropdown-text').allTextContents();
  await page.keyboard.press('Escape');
  await expect(listbox).toHaveCount(0);
  await expect(trigger).toHaveAttribute('aria-expanded', 'false');
  return { texts, selected };
}

async function chooseDropdownOption(
  page: Page,
  trigger: ReturnType<typeof summaryModel>,
  label: string,
  optionText: string,
): Promise<void> {
  await trigger.scrollIntoViewIfNeeded();
  await trigger.click();
  const listbox = page.getByRole('listbox', { name: label });
  await expect(listbox).toBeVisible();
  await listbox.getByRole('option', { name: optionText, exact: true }).click();
  await expect(listbox).toHaveCount(0);
  await expect(trigger).toHaveAttribute('aria-expanded', 'false');
}

async function listings(page: Page): Promise<number | undefined> {
  return page.evaluate(() => window.__mockBridge?.modelListings);
}

test('the model dropdowns list the installed models with muted placeholder when none is chosen', async ({ page }) => {
  await openSettings(page);
  const mutedColor = await page.evaluate(() => {
    const probe = document.createElement('span');
    probe.style.color = 'var(--muted)';
    document.body.append(probe);
    const color = getComputedStyle(probe).color;
    probe.remove();
    return color;
  });
  for (const [trigger, id, label] of [
    [summaryModel(page), 'summary-model', 'Title model'],
    [cleanupModel(page), 'cleanup-model', 'Post-processing model'],
  ] as const) {
    await expect(trigger).toBeEnabled();
    await expect(trigger).toHaveAttribute('id', id);
    await expect(trigger).toHaveText(CHOOSE_PLACEHOLDER);
    await expect(trigger).not.toHaveAttribute('title', /.*/);
    const val = trigger.locator('.dropdown-value');
    await expect(val).toHaveClass(/\bplaceholder\b/);
    await expect(val).toHaveCSS('color', mutedColor);
    expect(await readDropdownOptions(page, trigger, label)).toEqual({ texts: MODELS, selected: [] });
  }
});

test('choosing a model saves it, persists across reopen, and displays its checkmark', async ({ page }) => {
  await openSettings(page);
  await chooseDropdownOption(page, summaryModel(page), 'Title model', 'gemma3:4b');
  await expect(summaryModel(page)).toHaveText('gemma3:4b');
  await expect(summaryModel(page).locator('.dropdown-value')).not.toHaveClass(/\bplaceholder\b/);
  await expect
    .poll(async () => (await saved(page)).at(-1))
    .toEqual({ summaries: true, libraryOpen: true, vocabulary: DEFAULT, cleanup: false, summaryModel: 'gemma3:4b', cleanupModel: '', libraryWidth: 220, inputDevice: '', silenceSplitMs: 0, keepSegments: false, learnedVocabulary: DEFAULT_LEARNED, modelFolder: DEFAULT_MODEL, toggleShortcut: 'Opt+Cmd+D', pauseShortcut: 'Opt+Cmd+P', copySound: true, copyNotification: true, speechModel: '', autoCheckUpdates: false, autoPaste: false });
  await chooseDropdownOption(page, cleanupModel(page), 'Post-processing model', SAMPLE_MODEL);
  await expect(cleanupModel(page)).toHaveText(SAMPLE_MODEL);
  await expect
    .poll(async () => (await saved(page)).at(-1))
    .toEqual({ summaries: true, libraryOpen: true, vocabulary: DEFAULT, cleanup: false, summaryModel: 'gemma3:4b', cleanupModel: SAMPLE_MODEL, libraryWidth: 220, inputDevice: '', silenceSplitMs: 0, keepSegments: false, learnedVocabulary: DEFAULT_LEARNED, modelFolder: DEFAULT_MODEL, toggleShortcut: 'Opt+Cmd+D', pauseShortcut: 'Opt+Cmd+P', copySound: true, copyNotification: true, speechModel: '', autoCheckUpdates: false, autoPaste: false });
  await expect(alert(page)).toHaveCount(0);

  // Close and reopen Settings: saved selections persist with ✓ in each open list.
  await page.keyboard.press('Escape');
  await nextFrame(page);
  await expect(summaryModel(page)).toBeHidden();
  await button(page, 'Settings').click();
  await expect(summaryModel(page)).toBeEnabled();
  await expect(summaryModel(page)).toHaveText('gemma3:4b');
  await expect(cleanupModel(page)).toHaveText(SAMPLE_MODEL);
  for (const [trigger, label, chosen] of [
    [summaryModel(page), 'Title model', 'gemma3:4b'],
    [cleanupModel(page), 'Post-processing model', SAMPLE_MODEL],
  ] as const) {
    await trigger.scrollIntoViewIfNeeded();
    await trigger.click();
    const listbox = page.getByRole('listbox', { name: label });
    const selectedOpt = listbox.locator('[role="option"][aria-selected="true"]');
    await expect(selectedOpt).toHaveCount(1);
    await expect(selectedOpt.locator('.dropdown-text')).toHaveText(chosen);
    await expect(selectedOpt.locator('.check')).toHaveText('✓');
    await page.keyboard.press('Escape');
    await expect(listbox).toHaveCount(0);
  }
});

test('a saved model that is not installed is still shown, marked, alongside installed saved names', async ({ page }) => {
  await openSettings(page, { summaryModel: 'llama3:70b', cleanupModel: 'gemma3:4b' });
  await expect(summaryModel(page)).toBeEnabled();
  await expect(summaryModel(page)).toHaveText('llama3:70b (not installed)');
  await expect(cleanupModel(page)).toHaveText('gemma3:4b');
  expect(await readDropdownOptions(page, summaryModel(page), 'Title model')).toEqual({
    texts: ['llama3:70b (not installed)', ...MODELS],
    selected: ['llama3:70b (not installed)'],
  });
  expect(await readDropdownOptions(page, cleanupModel(page), 'Post-processing model')).toEqual({
    texts: MODELS,
    selected: ['gemma3:4b'],
  });
});

test('when Ollama returns no models installed, both dropdowns are disabled with placeholder while switches stay usable', async ({
  page,
}) => {
  await openSettings(page, { ollama: 'none' });
  await expect(page.getByText(DOWN_NOTE)).toHaveCount(0);
  await expect(cleanupSwitch(page)).toBeEnabled();
  await expect(summarySwitch(page)).toBeEnabled();
  for (const [trigger, labelFor] of [
    [cleanupModel(page), 'cleanup-model'],
    [summaryModel(page), 'summary-model'],
  ] as const) {
    await expect(trigger).toBeDisabled();
    await expect(trigger).toHaveText(NO_MODELS_PLACEHOLDER);
    await expect(trigger.locator('.dropdown-value')).toHaveClass(/\bplaceholder\b/);
    await expect(trigger).toHaveCSS('opacity', '0.45');
    await expect(page.locator(`#settings label[for="${labelFor}"]`)).toHaveCSS('opacity', '0.45');
  }
  await cleanupSwitch(page).click();
  await expect(cleanupSwitch(page)).toBeChecked();
  await summarySwitch(page).click();
  await expect(summarySwitch(page)).not.toBeChecked();
  await expect
    .poll(async () => (await saved(page)).at(-1))
    .toMatchObject({ cleanup: true, summaries: false, cleanupModel: '', summaryModel: '' });
});

test('while the models are listed the panel is open and the dropdowns wait', async ({ page }) => {
  await openSettings(page, { hold: 'ollama_models' });
  for (const trigger of [summaryModel(page), cleanupModel(page)]) {
    await expect(trigger).toBeDisabled();
    await expect(trigger).toHaveText(CHOOSE_PLACEHOLDER);
  }
  await expect(summarySwitch(page)).toBeEnabled();
  await expect(cleanupSwitch(page)).toBeEnabled();
  await expect(page.getByText('not installed')).toHaveCount(0);
  await expect(page.getByText('Local AI needs Ollama')).toHaveCount(0);
  await release(page, 'ollama_models');
  for (const [trigger, label] of [
    [summaryModel(page), 'Title model'],
    [cleanupModel(page), 'Post-processing model'],
  ] as const) {
    await expect(trigger).toBeEnabled();
    expect(await readDropdownOptions(page, trigger, label)).toEqual({ texts: MODELS, selected: [] });
  }
});

test('without Ollama all four Local AI controls are disabled and faded to 0.45, and one line says why', async ({ page }) => {
  await openSettings(page, { ollama: 'down' });
  const note = page.getByText(DOWN_NOTE);
  await expect(note).toBeVisible();
  await expect(note).toHaveAttribute('title', 'Local AI needs Ollama: connection refused.');
  for (const sw of [cleanupSwitch(page), summarySwitch(page)]) {
    await expect(sw).toBeDisabled();
    await expect(sw.locator('xpath=ancestor::label[1]')).toHaveCSS('opacity', '0.45');
  }
  for (const [trigger, labelFor] of [
    [cleanupModel(page), 'cleanup-model'],
    [summaryModel(page), 'summary-model'],
  ] as const) {
    await expect(trigger).toBeDisabled();
    await expect(trigger).toHaveText(CHOOSE_PLACEHOLDER);
    await expect(trigger).not.toHaveAttribute('title', /.*/);
    await expect(trigger).toHaveCSS('opacity', '0.45');
    await expect(page.locator(`#settings label[for="${labelFor}"]`)).toHaveCSS('opacity', '0.45');
  }
  await expect(page.getByText('not installed')).toHaveCount(0);
  expect(await saved(page)).toEqual([]);
});

test('without Ollama a saved model name is still displayed disabled without not-installed marker', async ({ page }) => {
  await openSettings(page, { ollama: 'down', summaryModel: 'gemma3:4b', cleanupModel: 'llama3:70b' });
  await expect(page.getByText(DOWN_NOTE)).toBeVisible();
  await expect(summaryModel(page)).toBeDisabled();
  await expect(summaryModel(page)).toHaveText('gemma3:4b');
  await expect(cleanupModel(page)).toBeDisabled();
  await expect(cleanupModel(page)).toHaveText('llama3:70b');
  await expect(page.getByText('not installed')).toHaveCount(0);
});

test('the models are listed each time the modal opens, and only then', async ({ page }) => {
  await open(page);
  expect(await listings(page)).toBe(0);
  await button(page, 'Settings').click();
  await expect(summaryModel(page)).toBeEnabled();
  expect(await listings(page)).toBe(1);
  await page.keyboard.press('Escape');
  await nextFrame(page);
  await expect(summaryModel(page)).toBeHidden();
  expect(await listings(page)).toBe(1);
  await button(page, 'Settings').click();
  await expect(summaryModel(page)).toBeVisible();
  expect(await listings(page)).toBe(2);
  await page.keyboard.press('Escape');
  await nextFrame(page);
  await expect(summaryModel(page)).toBeHidden();
  expect(await listings(page)).toBe(2);
  await button(page, 'Settings').click();
  await expect(summaryModel(page)).toBeVisible();
  expect(await listings(page)).toBe(3);
});

test('a model that cannot be saved says why', async ({ page }) => {
  await openSettings(page, { fail: 'settings_set' });
  await expect(summaryModel(page)).toBeEnabled();
  await chooseDropdownOption(page, summaryModel(page), 'Title model', 'gemma3:4b');
  await expect(alert(page)).toHaveText('Mock failure: settings_set');
});

test('a post-processing model that cannot be saved says why', async ({ page }) => {
  await openSettings(page, { fail: 'settings_set' });
  await expect(cleanupModel(page)).toBeEnabled();
  await chooseDropdownOption(page, cleanupModel(page), 'Post-processing model', 'gemma3:4b');
  await expect(alert(page)).toHaveText('Mock failure: settings_set');
});

test('without Ollama the panel fits the minimum size', async ({ page }) => {
  await page.setViewportSize({ width: 520, height: 380 });
  await openSettings(page, { ollama: 'down' });
  const note = page.getByText(DOWN_NOTE);
  await expect(note).toBeVisible();
  const fits = await page.evaluate(() => document.documentElement.scrollWidth <= document.documentElement.clientWidth);
  expect(fits, 'no horizontal scroll').toBe(true);
  for (const target of [note, summaryModel(page), page.getByText('Scriber 0.0.0-mock')]) {
    await target.scrollIntoViewIfNeeded();
    await expect(target).toBeInViewport();
  }
});

test('a stale listing is dropped and the latest one wins', async ({ page }) => {
  await openSettings(page, { hold: 'ollama_models' });
  await page.keyboard.press('Escape');
  await nextFrame(page);
  await expect(summaryModel(page)).toBeHidden();
  await button(page, 'Settings').click();
  await expect(summaryModel(page)).toBeVisible();
  await expect(summaryModel(page)).toBeDisabled();
  await release(page, 'ollama_models');
  expect(await listings(page)).toBe(2);
  for (const [trigger, label] of [
    [summaryModel(page), 'Title model'],
    [cleanupModel(page), 'Post-processing model'],
  ] as const) {
    await expect(trigger).toBeEnabled();
    expect(await readDropdownOptions(page, trigger, label)).toEqual({ texts: MODELS, selected: [] });
  }
});

test('a stale failed listing is dropped too', async ({ page }) => {
  await openSettings(page, { hold: 'ollama_models', ollama: 'down' });
  await page.keyboard.press('Escape');
  await nextFrame(page);
  await button(page, 'Settings').click();
  await release(page, 'ollama_models');
  await expect(page.getByText(DOWN_NOTE)).toBeVisible();
  expect(await listings(page)).toBe(2);
  await expect(summaryModel(page)).toBeDisabled();
});

// The modal itself: a native dialog, centred over a dimming overlay.

function modal(page: Page) {
  return page.getByRole('dialog', { name: 'Settings' });
}

function closeButton(page: Page) {
  return modal(page).getByRole('button', { name: 'Close', exact: true });
}

function settingsBody(page: Page) {
  return modal(page).locator('.settings-body');
}

async function settingsScrollTop(page: Page): Promise<number> {
  return settingsBody(page).evaluate((el) => el.scrollTop);
}

async function expectSettingsTopInScrollport(page: Page): Promise<void> {
  const heading = modal(page).getByRole('heading', { level: 3, name: 'Speech model', exact: true });
  const parakeet = modal(page).locator('.engine[data-model="parakeet-tdt-0.6b-v3"]');
  const [bodyBox, headingBox, parakeetBox] = await Promise.all([
    settingsBody(page).evaluate((el) => {
      const r = el.getBoundingClientRect();
      return { top: r.top + el.clientTop, bottom: r.top + el.clientTop + el.clientHeight };
    }),
    heading.boundingBox(),
    parakeet.boundingBox(),
  ]);
  expect(headingBox).not.toBeNull();
  expect(parakeetBox).not.toBeNull();
  if (headingBox === null || parakeetBox === null) throw new Error('missing Settings top geometry');
  expect(headingBox.y).toBeGreaterThanOrEqual(bodyBox.top);
  expect(headingBox.y + headingBox.height).toBeLessThanOrEqual(bodyBox.bottom);
  expect(parakeetBox.y).toBeGreaterThanOrEqual(bodyBox.top);
  expect(parakeetBox.y).toBeLessThan(bodyBox.bottom);
}

test('Settings is a native modal dialog over a dimming overlay', async ({ page }) => {
  await open(page);
  await expect(page.getByRole('dialog', { name: 'Settings' })).toHaveCount(0);
  await button(page, 'Settings').click();
  await expect(modal(page)).toBeVisible();
  expect(await modal(page).evaluate((d) => d.matches(':modal'))).toBe(true);
  expect(await modal(page).evaluate((d) => getComputedStyle(d, '::backdrop').backgroundColor)).toBe('rgba(0, 0, 0, 0.45)');
  await expect(page.getByRole('banner').getByRole('dialog')).toHaveCount(0);
  await expect(modal(page).getByRole('heading', { name: 'Settings' })).toBeVisible();
});

async function backdropY(page: Page): Promise<number> {
  return page.locator('.band').evaluate((band) => band.getBoundingClientRect().bottom + 2);
}

for (const { width, height, bandHeight } of [
  { width: 960, height: 640, bandHeight: 52 },
  { width: 520, height: 380, bandHeight: 44 },
]) {
  test(`the desktop band remains draggable in Settings and Notices at ${width}px`, async ({ page }) => {
    await page.setViewportSize({ width, height });
    await open(page, { notices: '1' });
    const gear = button(page, 'Settings');
    const strip = page.locator('.modal-drag-region');
    const notices = modal(page).locator('.notices');
    await expect(strip).toHaveCount(0);

    for (const view of ['Settings', 'Notices']) {
      await gear.click();
      if (view === 'Notices') await modal(page).getByRole('button', { name: 'Notices', exact: true }).click();

      const expectCurrentView = async () => {
        await expect(modal(page)).toBeVisible();
        if (view === 'Notices') await expect(notices).toBeVisible();
        else await expect(modal(page).getByRole('heading', { name: 'Speech model', exact: true })).toBeVisible();
      };
      await expectCurrentView();
      await expect(strip).toHaveCount(1);
      await expect(page.locator('#settings > .modal-drag-region[data-tauri-drag-region]')).toHaveCount(1);
      await expect(strip).toHaveAttribute('aria-hidden', 'true');
      await expect(strip).toBeEmpty();
      expect(await strip.evaluate((el: HTMLElement) => el.tabIndex)).toBe(-1);
      await expect(strip).toHaveCSS('position', 'fixed');
      await expect(strip).toHaveCSS('background-color', 'rgba(0, 0, 0, 0)');
      expect(await strip.boundingBox()).toEqual({ x: 0, y: 0, width, height: bandHeight });

      const belowBand = await backdropY(page);
      expect(belowBand - 2).toBe(bandHeight);
      for (const target of [modal(page), closeButton(page)]) {
        const top = await target.evaluate((el) => el.getBoundingClientRect().top);
        expect(top).toBeGreaterThanOrEqual(bandHeight);
      }
      expect(await strip.evaluate((el) => {
        const { width, height } = el.getBoundingClientRect();
        return [1, width / 2, width - 1].every((x) =>
          [0, height / 2, height - 1].every((y) => document.elementFromPoint(x, y) === el),
        );
      })).toBe(true);
      expect(await modal(page).evaluate((el, y) => document.elementFromPoint(5, y) === el, belowBand)).toBe(true);

      // Observe the real browser event path used by the Tauri drag handler.
      const observed = await strip.evaluateHandle((el) => {
        const events: Array<[string, number]> = [];
        const observe = (event: MouseEvent) => {
          if (event.target === el) events.push([event.type, event.detail]);
        };
        document.addEventListener('mousedown', observe);
        document.addEventListener('dblclick', observe);
        return events;
      });

      await page.mouse.click(5, 5);
      await expectCurrentView();
      await page.mouse.dblclick(width / 2, 5);
      await expectCurrentView();
      await page.mouse.move(width - 5, 5);
      await page.mouse.down();
      await page.mouse.move(5, belowBand, { steps: 4 });
      await page.mouse.up();
      await expectCurrentView();
      expect(await observed.jsonValue()).toEqual([
        ['mousedown', 1],
        ['mousedown', 1],
        ['mousedown', 2],
        ['dblclick', 2],
        ['mousedown', 1],
      ]);

      await page.mouse.click(5, belowBand);
      await expect(modal(page)).toBeHidden();
      await expect(strip).toHaveCount(0);
      await expect(gear).toBeFocused();
    }
  });
}

test('the modal is centred in the window', async ({ page }) => {
  await page.setViewportSize({ width: 960, height: 640 });
  await openSettings(page);
  const box = await modal(page).boundingBox();
  expect(box).not.toBeNull();
  expect(Math.abs((box?.x ?? 0) + (box?.width ?? 0) / 2 - 480)).toBeLessThanOrEqual(1);
  expect(Math.abs((box?.y ?? 0) + (box?.height ?? 0) / 2 - 320)).toBeLessThanOrEqual(1);
});

test('the whole modal shows in the narrowest wide window', async ({ page }) => {
  await page.setViewportSize({ width: 620, height: 380 });
  await openSettings(page);
  const box = await modal(page).boundingBox();
  expect(box?.width).toBe(588);
  expect(box?.x).toBeGreaterThanOrEqual(0);
  expect((box?.x ?? 0) + (box?.width ?? 0)).toBeLessThanOrEqual(620);
  expect(box?.y).toBeGreaterThanOrEqual(0);
  expect((box?.y ?? 0) + (box?.height ?? 0)).toBeLessThanOrEqual(380);
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= document.documentElement.clientWidth)).toBe(true);
  for (const target of [path(page), browse(page), editor(page), learnedPath(page), learnedBrowse(page), learnedEditor(page), cleanupSwitch(page), summarySwitch(page), summaryModel(page), cleanupModel(page)]) {
    await target.scrollIntoViewIfNeeded();
    await expect(target).toBeInViewport();
  }
});

test('a modal taller than the window scrolls inside itself', async ({ page }) => {
  await page.setViewportSize({ width: 520, height: 240 });
  await openSettings(page, { ollama: 'down' });
  const body = page.locator('.settings-body');
  expect(await body.evaluate((b) => b.scrollHeight > b.clientHeight)).toBe(true);
  const box = await modal(page).boundingBox();
  expect(box?.y).toBeGreaterThanOrEqual(0);
  expect((box?.y ?? 0) + (box?.height ?? 0)).toBeLessThanOrEqual(240);
  const note = page.getByText(DOWN_NOTE);
  await note.scrollIntoViewIfNeeded();
  await expect(note).toBeInViewport();
  expect(await page.evaluate(() => document.documentElement.scrollHeight <= window.innerHeight)).toBe(true);
});

test('the checked speech model radio has the focus on opening, by click or by Enter, with the body scrolled to the top', async ({
  page,
}) => {
  await page.setViewportSize({ width: 520, height: 380 });
  await open(page);
  await button(page, 'Settings').click();
  const whisper = modal(page).getByRole('radio', { name: /Whisper large-v3-turbo/ });
  await expect(whisper).toBeChecked();
  await expect(whisper).toBeFocused();
  expect(await settingsBody(page).evaluate((el) => el.scrollHeight > el.clientHeight)).toBe(true);
  expect(await settingsScrollTop(page)).toBe(0);
  await expectSettingsTopInScrollport(page);

  await settingsBody(page).evaluate((el) => {
    el.scrollTop = el.scrollHeight;
  });
  expect(await settingsScrollTop(page)).toBeGreaterThan(0);

  await page.keyboard.press('Escape');
  await nextFrame(page);
  await button(page, 'Settings').focus();
  await page.keyboard.press('Enter');
  await expect(whisper).toBeChecked();
  await expect(whisper).toBeFocused();
  expect(await settingsScrollTop(page)).toBe(0);
  await expectSettingsTopInScrollport(page);
});

test('Tab stays inside the modal', async ({ page }) => {
  await openSettings(page);
  await expect(summaryModel(page)).toBeEnabled();
  for (let i = 0; i < 10; i++) {
    await page.keyboard.press('Tab');
    const inside = await page.evaluate(() => document.activeElement === document.body || (document.querySelector('#settings')?.contains(document.activeElement) ?? false));
    expect(inside).toBe(true);
  }
});

test('Escape closes the modal from the textbox and from a switch', async ({ page }) => {
  await openSettings(page);
  await page.keyboard.press('Escape');
  await expect(modal(page)).toBeHidden();
  await nextFrame(page);
  await button(page, 'Settings').click();
  await cleanupSwitch(page).focus();
  await page.keyboard.press('Escape');
  await expect(modal(page)).toBeHidden();
  await nextFrame(page);
  await expect(button(page, 'Settings')).toBeFocused();
});

test('the Close button closes the modal and returns the focus to the gear', async ({ page }) => {
  await openSettings(page);
  await button(page, 'Close').click();
  await expect(modal(page)).toBeHidden();
  await nextFrame(page);
  await expect(button(page, 'Settings')).toBeFocused();
});

test('a click on the overlay closes the modal; a click inside does not', async ({ page }) => {
  await openSettings(page);
  await vocabularyGroup(page).locator('.caption').click();
  await expect(modal(page)).toBeVisible();
  await page.mouse.click(5, await backdropY(page));
  await expect(modal(page)).toBeHidden();
  await nextFrame(page);
  await expect(button(page, 'Settings')).toBeFocused();
});

test('a drag from inside the modal released on the overlay leaves it open', async ({ page }) => {
  await openSettings(page);
  const box = await vocabularyGroup(page).locator('.caption').boundingBox();
  await page.mouse.move((box?.x ?? 0) + (box?.width ?? 0) / 2, (box?.y ?? 0) + (box?.height ?? 0) / 2);
  await page.mouse.down();
  await page.mouse.move(5, await backdropY(page));
  await page.mouse.up();
  await nextFrame(page);
  await expect(modal(page)).toBeVisible();
  expect(await saved(page)).toEqual([]);
});

test('the version moved from the window into Settings › About', async ({ page }) => {
  await openSettings(page);
  await expect(page.getByRole('dialog', { name: 'Settings' }).getByText('Scriber 0.0.0-mock')).toBeVisible();
  await expect(page.getByRole('contentinfo')).toHaveCount(0);
  await page.keyboard.press('Escape');
  await expect(page.getByText('Scriber 0.0.0-mock')).toBeHidden();
});

test('About is the last section in Settings, below the status row', async ({ page }) => {
  await openSettings(page, { ollama: 'down', fail: 'vocabulary_open' });
  await editor(page).click();
  await expect(alert(page)).toBeVisible();
  await expect(page.locator('.settings .note')).toHaveClass(/visually-hidden/);
  await expect(page.locator('.settings-col > .about:last-child .version')).toHaveText('Scriber 0.0.0-mock');
});

test('Settings renders the six desktop sections in order with section headings and rules', async ({ page }) => {
  await openSettings(page);
  const sections = modal(page).locator('h3.section');
  await expect(sections).toHaveText(['Speech model', 'Vocabulary', 'Recording', 'Local AI', 'Updates', 'About']);
  const columns = settingsBody(page).locator(':scope > .settings-cols > .settings-col');
  await expect(columns).toHaveCount(2);
  await expect(columns.first().locator('h3.section')).toHaveText(['Speech model', 'Vocabulary']);
  await expect(columns.last().locator('h3.section')).toHaveText(['Recording', 'Local AI', 'Updates', 'About']);
  for (const i of [0, 2]) {
    for (const property of ['margin-top', 'padding-top', 'border-top-width']) {
      await expect(sections.nth(i)).toHaveCSS(property, '0px');
    }
  }
  for (let i = 0; i < 6; i++) {
    if (i !== 0 && i !== 2) await expect(sections.nth(i)).toHaveCSS('border-top-width', '1px');
    await expect(sections.nth(i)).toHaveCSS('font-size', '13px');
    await expect(sections.nth(i)).toHaveCSS('font-weight', '600');
  }
  await expect(modal(page).locator('.version')).toHaveCSS('font-family', /Commit Mono/);
  await expect(page.locator('body')).toHaveCSS('font-family', /Instrument Sans/);
  await expect(browse(page)).toHaveCSS('border-radius', '3px');
  await expect(browse(page)).toHaveCSS('border-top-width', '1px');
  await expect(modal(page)).toHaveCSS('border-radius', '4px');
});

test('Notices opens from About with the seven third-party rows and restores focus on Back', async ({ page }) => {
  await openSettings(page);
  const noticesBtn = modal(page).getByRole('button', { name: 'Notices', exact: true });
  await noticesBtn.click();
  const back = modal(page).getByRole('button', { name: 'Back to settings', exact: true });
  await expect(back).toBeVisible();
  await expect(back).toBeFocused();
  await expect(modal(page).getByRole('heading', { level: 3, name: 'Notices' })).toBeVisible();

  await expect(settingsBody(page).locator(':scope > .settings-cols')).toHaveCount(0);
  await expect(settingsBody(page).locator(':scope > .notices')).toBeVisible();
  const rows = modal(page).locator('.notices li');
  await expect(rows).toHaveCount(7);
  await expect(modal(page).locator('.notices')).not.toContainText('whisper.cpp');
  const expected: readonly (readonly [string, string, string, string, string | null])[] = [
    [
      'Parakeet TDT 0.6B v3',
      'NVIDIA',
      'CC BY 4.0',
      'https://creativecommons.org/licenses/by/4.0/',
      'Converted to 8-bit GGUF for transcribe.cpp.',
    ],
    [
      'Qwen3-ASR 1.7B',
      'Qwen',
      'Apache 2.0',
      'https://www.apache.org/licenses/LICENSE-2.0',
      'Converted to 8-bit GGUF for transcribe.cpp.',
    ],
    ['Whisper large-v3-turbo', 'OpenAI', 'MIT', 'https://github.com/openai/whisper/blob/main/LICENSE', null],
    ['transcribe.cpp', 'Handy Computer', 'MIT', 'https://github.com/handy-computer/transcribe.cpp/blob/main/LICENSE', null],
    [
      'SCOWL 2020.12.07 English Word Lists',
      'Kevin Atkinson and contributors',
      'Copyright notice',
      'https://github.com/en-wl/wordlist/blob/rel-2020.12.07/scowl/Copyright',
      null,
    ],
    ['Instrument Sans, Commit Mono', 'Their authors', 'SIL OFL 1.1', 'https://openfontlicense.org', null],
    ['Font Awesome Free icons', 'Fonticons', 'CC BY 4.0', 'https://creativecommons.org/licenses/by/4.0/', null],
  ];
  for (const [i, [what, who, licence, href, note]] of expected.entries()) {
    const row = rows.nth(i);
    await expect(row.locator('.what')).toHaveText(what);
    await expect(row.locator('.who')).toHaveText(who);
    const link = row.getByRole('link', { name: licence, exact: true });
    await expect(link).toHaveAttribute('href', href);
    await expect(link).toHaveAttribute('target', '_blank');
    await expect(link).toHaveAttribute('rel', 'noreferrer');
    if (note !== null) {
      await expect(row.locator('.note')).toHaveText(note);
    } else {
      await expect(row.locator('.note')).toHaveCount(0);
    }
  }

  await page.keyboard.press('Enter');
  await expect(modal(page).locator('h3.section')).toHaveCount(6);
  await expect(noticesBtn).toBeFocused();
});

test('closing Notices via Close, Escape or backdrop restores gear focus and reopening starts on Settings', async ({ page }) => {
  await open(page, { notices: '1' });
  await button(page, 'Settings').click();
  await expect(modal(page).locator('h3.section')).toHaveCount(6);
  await expect(modal(page).locator('.notices')).toHaveCount(0);

  // Close button
  await modal(page).getByRole('button', { name: 'Notices', exact: true }).click();
  await expect(modal(page).locator('.notices')).toBeVisible();
  await modal(page).getByRole('button', { name: 'Close', exact: true }).click();
  await expect(modal(page)).toBeHidden();
  await nextFrame(page);
  await expect(button(page, 'Settings')).toBeFocused();

  // Reopen starts on Settings; Escape from Notices
  await button(page, 'Settings').click();
  await expect(modal(page).locator('h3.section')).toHaveCount(6);
  await expect(modal(page).locator('.notices')).toHaveCount(0);
  await modal(page).getByRole('button', { name: 'Notices', exact: true }).click();
  await expect(modal(page).locator('.notices')).toBeVisible();
  await page.keyboard.press('Escape');
  await expect(modal(page)).toBeHidden();
  await nextFrame(page);
  await expect(button(page, 'Settings')).toBeFocused();

  // Reopen starts on Settings; backdrop click from Notices
  await button(page, 'Settings').click();
  await expect(modal(page).locator('h3.section')).toHaveCount(6);
  await modal(page).getByRole('button', { name: 'Notices', exact: true }).click();
  await expect(modal(page).locator('.notices')).toBeVisible();
  await page.mouse.click(5, await backdropY(page));
  await expect(modal(page)).toBeHidden();
  await nextFrame(page);
  await expect(button(page, 'Settings')).toBeFocused();

  // Reopen starts on Settings again
  await button(page, 'Settings').click();
  await expect(modal(page).locator('h3.section')).toHaveCount(6);
  await expect(modal(page).locator('.notices')).toHaveCount(0);
});

function splitSelect(page: Page) {
  return page.getByRole('button', { name: 'Split into parts at a pause' });
}

test('the silence split is chosen in Settings and saved', async ({ page }) => {
  await openSettings(page);
  await expect(splitSelect(page)).toHaveAttribute('id', 'silence-split');
  await expect(splitSelect(page)).toHaveText('Off');
  expect(await readDropdownOptions(page, splitSelect(page), 'Split into parts at a pause')).toEqual({
    texts: ['Off', '1.5 s', '2.5 s', '4 s'],
    selected: ['Off'],
  });
  await chooseDropdownOption(page, splitSelect(page), 'Split into parts at a pause', '2.5 s');
  await expect.poll(async () => ((await saved(page)).at(-1) as { silenceSplitMs?: number } | undefined)?.silenceSplitMs).toBe(2500);
  await expect(splitSelect(page)).toHaveText('2.5 s');
});

test('a saved silence split outside the four is shown first, selected', async ({ page }) => {
  await openSettings(page, { silenceSplitMs: '3000' });
  await expect(splitSelect(page)).toBeEnabled();
  await expect(splitSelect(page)).toHaveText('3 s');
  expect(await readDropdownOptions(page, splitSelect(page), 'Split into parts at a pause')).toEqual({
    texts: ['3 s', 'Off', '1.5 s', '2.5 s', '4 s'],
    selected: ['3 s'],
  });
  // Re-choosing the current value closes without saving.
  await chooseDropdownOption(page, splitSelect(page), 'Split into parts at a pause', '3 s');
  expect(await saved(page)).toEqual([]);
  // Choosing another value persists its numeric milliseconds.
  await chooseDropdownOption(page, splitSelect(page), 'Split into parts at a pause', '1.5 s');
  await expect.poll(async () => ((await saved(page)).at(-1) as { silenceSplitMs?: number } | undefined)?.silenceSplitMs).toBe(1500);
  await expect(splitSelect(page)).toHaveText('1.5 s');
});

test('a silence split that fails to save says so', async ({ page }) => {
  await openSettings(page, { fail: 'settings_set' });
  await chooseDropdownOption(page, splitSelect(page), 'Split into parts at a pause', '4 s');
  await expect(alert(page)).toContainText('Mock failure: settings_set');
});

test('searchable model dropdown filters case-insensitively, handles empty results safely, and pause list never searches', async ({
  page,
}) => {
  await openSettings(page, { manyModels: '1' });
  // Pause list has <= 8 options and never renders a search box.
  await splitSelect(page).scrollIntoViewIfNeeded();
  await splitSelect(page).click();
  await expect(page.getByRole('listbox', { name: 'Split into parts at a pause' })).toBeVisible();
  await expect(page.getByRole('searchbox')).toHaveCount(0);
  await page.keyboard.press('Escape');

  // Model list (> 8 options) opens with Search models focused.
  await cleanupModel(page).scrollIntoViewIfNeeded();
  await expect(cleanupModel(page)).toBeEnabled();
  await cleanupModel(page).click();
  const search = page.getByRole('searchbox', { name: 'Search models' });
  const listbox = page.getByRole('listbox', { name: 'Post-processing model' });
  await expect(search).toBeVisible();
  await expect(search).toHaveAttribute('placeholder', 'Search models');
  await expect(search).toBeFocused();
  await expect(listbox.getByRole('option')).toHaveCount(12);

  // Pointer hover updates the active highlight.
  const firstOpt = listbox.getByRole('option').first();
  await firstOpt.hover();
  await expect(firstOpt).toHaveClass(/\bactive\b/);

  // Case-insensitive substring filter narrows options and keeps active option valid.
  await search.fill('QWEN');
  await expect(listbox.locator('[role="option"] .dropdown-text')).toHaveText([
    'qwen3.8:27b-mlx',
    'qwen3.8:8b',
    'qwen3.8:14b',
    'qwen3-coder:30b',
  ]);
  await expect(listbox).toHaveAttribute('aria-activedescendant', 'cleanup-model-opt-0');

  // Non-matching query shows empty message and keeps active-option state safe across navigation keys.
  await search.fill('nonexistent-model-xyz');
  await expect(listbox.getByRole('option')).toHaveCount(0);
  await expect(page.getByText('No models match.')).toBeVisible();
  await expect(listbox).not.toHaveAttribute('aria-activedescendant', /.*/);
  for (const k of ['ArrowDown', 'ArrowUp', 'Home', 'End', 'Enter']) {
    await page.keyboard.press(k);
    await expect(listbox).not.toHaveAttribute('aria-activedescendant', /.*/);
  }
  await expect(page.getByText('No models match.')).toBeVisible();
  expect(await saved(page)).toEqual([]);

  // Filtering to a match and pressing Enter commits it and closes.
  await search.fill('CODER');
  await expect(listbox.locator('[role="option"] .dropdown-text')).toHaveText(['qwen3-coder:30b']);
  await page.keyboard.press('Enter');
  await expect(listbox).toHaveCount(0);
  await expect(cleanupModel(page)).toHaveText('qwen3-coder:30b');
  await expect(cleanupModel(page)).toBeFocused();
  await expect.poll(async () => ((await saved(page)).at(-1) as { cleanupModel?: string } | undefined)?.cleanupModel).toBe('qwen3-coder:30b');
});

test('open dropdown popover dismisses on outside click, viewport resize, and dialog close without saving', async ({ page }) => {
  await page.setViewportSize({ width: 960, height: 720 });
  await openSettings(page, { manyModels: '1' });
  await cleanupModel(page).scrollIntoViewIfNeeded();
  await expect(cleanupModel(page)).toBeEnabled();

  // Outside click dismisses only the popover and saves nothing.
  await cleanupModel(page).click();
  const listbox = page.getByRole('listbox', { name: 'Post-processing model' });
  await expect(listbox).toBeVisible();
  expect(await page.evaluate(() => document.elementFromPoint(5, 5)?.matches('.dropdown-scrim'))).toBe(true);
  await page.mouse.click(5, 5);
  await expect(listbox).toHaveCount(0);
  await expect(modal(page)).toBeVisible();
  expect(await saved(page)).toEqual([]);

  // Viewport resize dismisses the popover without saving.
  await cleanupModel(page).click();
  await expect(listbox).toBeVisible();
  await page.setViewportSize({ width: 880, height: 680 });
  await expect(listbox).toHaveCount(0);
  await expect(modal(page)).toBeVisible();
  expect(await saved(page)).toEqual([]);

  // Programmatic dialog close clears popup state so reopening starts closed.
  await cleanupModel(page).click();
  await expect(listbox).toBeVisible();
  await page.evaluate(() => {
    document.querySelector<HTMLDialogElement>('#settings')?.close();
  });
  await nextFrame(page);
  await expect(modal(page)).toBeHidden();
  await button(page, 'Settings').click();
  await expect(modal(page)).toBeVisible();
  await expect(listbox).toHaveCount(0);
  await expect(cleanupModel(page)).toHaveAttribute('aria-expanded', 'false');
  expect(await saved(page)).toEqual([]);
});

test('dropdown positions below when room permits and above near the bottom edge, matching trigger width', async ({ page }) => {
  await page.setViewportSize({ width: 760, height: 720 });
  await openSettings(page);

  // Near top of scrollport: opens 4 px below.
  await splitSelect(page).scrollIntoViewIfNeeded();
  await splitSelect(page).click();
  const splitBox = await splitSelect(page).boundingBox();
  const splitPopover = await modal(page).locator('.dropdown-popover').boundingBox();
  expect(splitBox).not.toBeNull();
  expect(splitPopover).not.toBeNull();
  if (splitBox === null || splitPopover === null) throw new Error('missing split boxes');
  expect(Math.abs(splitPopover.width - splitBox.width)).toBeLessThanOrEqual(1);
  expect(Math.abs(splitPopover.y - (splitBox.y + splitBox.height + 4))).toBeLessThanOrEqual(1);
  await page.keyboard.press('Escape');

  // Place Title model near the viewport bottom so the list opens above it.
  await summaryModel(page).evaluate((trigger) => {
    const body = trigger.closest(".settings-body");
    if (body === null) throw new Error("missing Settings body");
    body.scrollTop += trigger.getBoundingClientRect().bottom - (innerHeight - 90);
  });
  await nextFrame(page);
  await summaryModel(page).click();
  const summaryBox = await summaryModel(page).boundingBox();
  const summaryPopover = await modal(page).locator('.dropdown-popover').boundingBox();
  expect(summaryBox).not.toBeNull();
  expect(summaryPopover).not.toBeNull();
  if (summaryBox === null || summaryPopover === null) throw new Error('missing summary boxes');
  expect(Math.abs(summaryPopover.width - summaryBox.width)).toBeLessThanOrEqual(1);
  expect(Math.abs(summaryPopover.y + summaryPopover.height - (summaryBox.y - 4))).toBeLessThanOrEqual(1);
  expect(summaryPopover.height).toBeLessThanOrEqual(280);
});

test('long dropdown values truncate with ellipsis inside trigger and listbox without horizontal overflow', async ({ page }) => {
  await page.setViewportSize({ width: 620, height: 480 });
  const longModel = `${'long-model-name-'.repeat(8)}v1`;
  const fullLabel = `${longModel} (not installed)`;
  await openSettings(page, { summaryModel: longModel });
  await expect(summaryModel(page)).toBeEnabled();
  await summaryModel(page).scrollIntoViewIfNeeded();
  await expect(summaryModel(page)).toHaveAttribute('title', fullLabel);
  const triggerMetrics = await summaryModel(page).evaluate((el) => {
    const val = el.querySelector('.dropdown-value');
    const body = el.closest('.settings-body');
    return {
      fitsBody: body !== null && el.getBoundingClientRect().right <= body.getBoundingClientRect().right + 1,
      truncated: val !== null && val.scrollWidth > val.clientWidth,
      ellipsis: val !== null && getComputedStyle(val).textOverflow === 'ellipsis',
      noWindowScrollX: document.documentElement.scrollWidth <= document.documentElement.clientWidth,
    };
  });
  expect(triggerMetrics).toEqual({ fitsBody: true, truncated: true, ellipsis: true, noWindowScrollX: true });

  await summaryModel(page).click();
  const firstOption = page.getByRole('listbox', { name: 'Title model' }).getByRole('option').first();
  await expect(firstOption).toHaveAttribute('title', fullLabel);
  const optMetrics = await firstOption.evaluate((el) => {
    const text = el.querySelector('.dropdown-text');
    const pop = el.closest('.dropdown-popover');
    return {
      truncated: text !== null && text.scrollWidth > text.clientWidth,
      ellipsis: text !== null && getComputedStyle(text).textOverflow === 'ellipsis',
      fitsPopover: pop !== null && el.getBoundingClientRect().right <= pop.getBoundingClientRect().right + 1,
    };
  });
  expect(optMetrics).toEqual({ truncated: true, ellipsis: true, fitsPopover: true });
});

function resetOpener(page: Page) {
  return modal(page).getByRole('button', { name: 'Reset to defaults', exact: true });
}

function confirmation(page: Page) {
  return page.getByRole('dialog', { name: 'Reset settings to defaults?' });
}

function confirmButton(page: Page, name: 'Cancel' | 'Reset') {
  return confirmation(page).getByRole('button', { name, exact: true });
}

/** Changes settings of several kinds with the window's own controls. */
async function changeSettings(page: Page): Promise<void> {
  await browse(page).click();
  await learnedBrowse(page).click();
  await modelBrowse(page).click();
  await modal(page).getByRole('switch', { name: 'Play a sound when recording starts and when the transcript is copied' }).click();
  await modal(page).getByRole('switch', { name: 'Show a notification when the transcript is copied' }).click();
  await modal(page).getByRole('switch', { name: 'Enable post-processing with local AI (Ollama)' }).click();
  await modal(page).getByRole('switch', { name: 'Generate library titles with local AI (Ollama)' }).click();
  await modal(page).getByRole('checkbox', { name: 'Paste automatically' }).click();
  await modal(page).getByRole('button', { name: 'Split into parts at a pause' }).click();
  await page.getByRole('option', { name: '4 s', exact: true }).click();
  await modal(page).getByRole('button', { name: 'Post-processing model' }).click();
  await page.getByRole('option', { name: 'gemma3:4b', exact: true }).click();
  await shortcutButton(page).click();
  await page.keyboard.press('Meta+Alt+KeyK');
  await modal(page).getByRole('button', { name: /^Pause shortcut/ }).click();
  await page.keyboard.press('Meta+Alt+KeyJ');
  await expect(shortcutButton(page)).toHaveText('⌥⌘K');
  await expect(path(page)).toHaveValue(PICKED_NAME);
}

async function expectEveryDefault(page: Page): Promise<void> {
  await expect(path(page)).toHaveValue(DEFAULT_NAME);
  await expect(learnedPath(page)).toHaveValue(DEFAULT_LEARNED_NAME);
  await expect(modelPath(page)).toHaveValue(DEFAULT_MODEL_NAME);
  await expect(modal(page).getByRole('switch', { name: 'Play a sound when recording starts and when the transcript is copied' })).toBeChecked();
  await expect(modal(page).getByRole('switch', { name: 'Show a notification when the transcript is copied' })).toBeChecked();
  await expect(modal(page).getByRole('switch', { name: 'Enable post-processing with local AI (Ollama)' })).not.toBeChecked();
  await expect(modal(page).getByRole('switch', { name: 'Generate library titles with local AI (Ollama)' })).toBeChecked();
  await expect(modal(page).getByRole('checkbox', { name: 'Paste automatically' })).not.toBeChecked();
  await expect(modal(page).getByRole('button', { name: 'Split into parts at a pause' })).toHaveText('Off');
  await expect(modal(page).getByRole('button', { name: 'Post-processing model' })).not.toContainText('gemma3:4b');
  await expect(shortcutButton(page)).toHaveText('⌥⌘D');
  await expect(modal(page).getByRole('button', { name: /^Pause shortcut/ })).toHaveText('⌥⌘P');
}

test('Reset to defaults puts every control back after asking', async ({ page }) => {
  await openSettings(page, { pick: PICKED });
  await changeSettings(page);
  await resetOpener(page).click();
  await expect(confirmation(page)).toContainText(
    'Every setting goes back to its default, including the shortcuts, speech model and file locations. Recordings, vocabulary files and downloaded models aren’t deleted.',
  );
  await expect(confirmButton(page, 'Cancel')).toBeFocused();
  await confirmButton(page, 'Reset').click();
  await expect(confirmation(page)).toBeHidden();
  await expect(modal(page).locator('.about').getByRole('status')).toHaveText('Reset');
  await expect(modal(page).locator('.about .reset')).toBeFocused();
  await expectEveryDefault(page);
  await expect(modal(page).locator('.about').getByRole('status')).toHaveText('', { timeout: 4000 });
  // The reset is what was saved: it survives reopening.
  await modal(page).getByRole('button', { name: 'Close', exact: true }).click();
  await button(page, 'Settings').click();
  await expectEveryDefault(page);
});

test('a reset puts another chosen speech model back to Automatic', async ({ page }) => {
  await openSettings(page);
  const automatic = modal(page).getByRole('radio', { name: /Whisper large-v3-turbo/ });
  const parakeet = modal(page).getByRole('radio', { name: /Parakeet/ });
  await expect(automatic).toBeChecked();
  await modal(page).locator('.engine', { hasText: 'Parakeet' }).click();
  await expect(parakeet).toBeChecked();
  await resetOpener(page).click();
  await confirmButton(page, 'Reset').click();
  await expect(confirmation(page)).toBeHidden();
  await expect(automatic).toBeChecked();
});

test('a reset that saved says when the session cannot be read afterwards', async ({ page }) => {
  await openSettings(page);
  await page.evaluate(() => window.__mockBridge?.setFail('dictation_state'));
  await resetOpener(page).click();
  await confirmButton(page, 'Reset').click();
  await expect(confirmation(page)).toBeHidden();
  await expect(alert(page)).toHaveText('Mock failure: dictation_state');
});

test('Cancel and Escape change nothing and give the button its focus back', async ({ page }) => {
  await openSettings(page, { pick: PICKED });
  await changeSettings(page);
  const before = await saved(page);
  for (const dismiss of [() => confirmButton(page, 'Cancel').click(), () => page.keyboard.press('Escape')]) {
    await resetOpener(page).click();
    await expect(confirmation(page)).toBeVisible();
    await dismiss();
    await expect(confirmation(page)).toBeHidden();
    await expect(resetOpener(page)).toBeFocused();
    await expect(modal(page)).toBeVisible();
    await expect(shortcutButton(page)).toHaveText('⌥⌘K');
    await expect(path(page)).toHaveValue(PICKED_NAME);
  }
  expect(await saved(page)).toEqual(before);
});

test('a refused reset says why in the confirmation, changes nothing, and Reset tries again', async ({ page }) => {
  await openSettings(page, { pick: PICKED });
  await changeSettings(page);
  await page.evaluate(() => window.__mockBridge?.setFail('settings_reset'));
  await resetOpener(page).click();
  await confirmButton(page, 'Reset').click();
  await expect(confirmation(page).getByRole('alert')).toHaveText('Mock failure: settings_reset');
  await expect(shortcutButton(page)).toHaveText('⌥⌘K');
  await expect(path(page)).toHaveValue(PICKED_NAME);
  await expect(alert(page)).toHaveCount(1);
  await page.evaluate(() => window.__mockBridge?.setFail(null));
  await confirmButton(page, 'Reset').click();
  await expect(confirmation(page)).toBeHidden();
  await expectEveryDefault(page);
});

test('while the reset saves, both buttons are disabled and Escape does nothing', async ({ page }) => {
  await openSettings(page);
  await resetOpener(page).click();
  await hold(page, 'settings_reset');
  await confirmButton(page, 'Reset').click();
  await expect(confirmButton(page, 'Reset')).toBeDisabled();
  await expect(confirmButton(page, 'Reset')).toHaveAttribute('aria-busy', 'true');
  await expect(confirmButton(page, 'Cancel')).toBeDisabled();
  await page.keyboard.press('Escape');
  await page.keyboard.press('Escape');
  await nextFrame(page);
  await expect(confirmation(page)).toBeVisible();
  await release(page, 'settings_reset');
  await expect(confirmation(page)).toBeHidden();
});

test('opening the confirmation stops a shortcut capture and turns the global shortcuts back on', async ({ page }) => {
  await openSettings(page);
  await shortcutButton(page).click();
  await expect(shortcutButton(page)).toHaveText('Press a shortcut…');
  await resetOpener(page).click();
  await expect(confirmation(page)).toBeVisible();
  await expect(page.getByText('Press a shortcut…')).toHaveCount(0);
  await expect.poll(() => page.evaluate(() => window.__mockBridge?.shortcutCaptures)).toEqual([true, false]);
});

function shortcutButton(page: Page) {
  return page.getByRole('button', { name: 'Toggle dictation shortcut' });
}

test('the toggle shortcut shows ⌥⌘D at launch and arms a capture', async ({ page }) => {
  await openSettings(page);
  const button = shortcutButton(page);
  await expect(button).toBeVisible();
  await expect(button).toHaveText('⌥⌘D');
  await expect(button).toHaveAttribute('aria-keyshortcuts', 'Alt+Meta+D');
  await expect(button).toHaveAttribute('title', 'Alt+Meta+D');
  await button.click();
  await expect(button).toHaveText('Press a shortcut…');
  expect(await saved(page)).toEqual([]);
});

test('a captured shortcut is saved and shown', async ({ page }) => {
  await openSettings(page);
  await shortcutButton(page).click();
  await page.keyboard.press('Meta+Alt+KeyK');
  await expect(shortcutButton(page)).toHaveText('⌥⌘K');
  await expect(shortcutButton(page)).toHaveAttribute('aria-keyshortcuts', 'Alt+Meta+K');
  await expect.poll(async () => (await saved(page)).at(-1)).toMatchObject({ toggleShortcut: 'Opt+Cmd+K' });
  await expect(alert(page)).toHaveCount(0);
});

test('Escape cancels a capture, leaves the dialog open and saves nothing', async ({ page }) => {
  await openSettings(page);
  await shortcutButton(page).click();
  await expect(shortcutButton(page)).toHaveText('Press a shortcut…');
  await page.keyboard.press('Escape');
  await expect(page.getByRole('dialog', { name: 'Settings' })).toBeVisible();
  await expect(shortcutButton(page)).toHaveText('⌥⌘D');
  expect(await saved(page)).toEqual([]);
  await expect(alert(page)).toHaveCount(0);
});

test('a key without ⌥ or ⌘ is refused and the capture stays armed', async ({ page }) => {
  await openSettings(page);
  await shortcutButton(page).click();
  await page.keyboard.press('d');
  await expect(alert(page)).toHaveText('A shortcut needs ⌥ or ⌘.');
  await expect(shortcutButton(page)).toHaveText('Press a shortcut…');
  expect(await saved(page)).toEqual([]);
});

test('a key that cannot be a shortcut is refused', async ({ page }) => {
  await openSettings(page);
  await shortcutButton(page).click();
  await page.keyboard.press('Meta+Alt+Digit1');
  await expect(alert(page)).toHaveText('That key cannot be a shortcut.');
  await expect(shortcutButton(page)).toHaveText('Press a shortcut…');
  expect(await saved(page)).toEqual([]);
});

test('a shortcut that cannot be saved says why and keeps the saved one', async ({ page }) => {
  await openSettings(page, { fail: 'settings_set' });
  await shortcutButton(page).click();
  await page.keyboard.press('Meta+Alt+KeyK');
  await expect(alert(page)).toHaveText('Mock failure: settings_set');
  await expect(shortcutButton(page)).toHaveText('⌥⌘D');
});
function pauseButton(page: Page) {
  return page.getByRole('button', { name: 'Pause shortcut' });
}

test('the pause shortcut shows ⌥⌘P at launch and arms a capture', async ({ page }) => {
  await openSettings(page);
  const button = pauseButton(page);
  await expect(button).toBeVisible();
  await expect(button).toHaveText('⌥⌘P');
  await expect(button).toHaveAttribute('aria-keyshortcuts', 'Alt+Meta+P');
  await expect(button).toHaveAttribute('title', 'Alt+Meta+P');
  await expect(button).toHaveAccessibleName('Pause shortcut: ⌥⌘P');
  await button.click();
  await expect(button).toHaveText('Press a shortcut…');
  expect(await saved(page)).toEqual([]);
  await expect(shortcutButton(page)).toHaveText('⌥⌘D');
});

test('a captured pause shortcut is saved and shown, leaving the toggle alone', async ({ page }) => {
  await openSettings(page);
  await pauseButton(page).click();
  await page.keyboard.press('Meta+Alt+KeyJ');
  await expect(pauseButton(page)).toHaveText('⌥⌘J');
  await expect(pauseButton(page)).toHaveAttribute('aria-keyshortcuts', 'Alt+Meta+J');
  await expect.poll(async () => (await saved(page)).at(-1)).toMatchObject({ pauseShortcut: 'Opt+Cmd+J', toggleShortcut: 'Opt+Cmd+D' });
  await expect(alert(page)).toHaveCount(0);
});

test('Escape cancels a pause capture and saves nothing', async ({ page }) => {
  await openSettings(page);
  await pauseButton(page).click();
  await expect(pauseButton(page)).toHaveText('Press a shortcut…');
  await page.keyboard.press('Escape');
  await expect(page.getByRole('dialog', { name: 'Settings' })).toBeVisible();
  await expect(pauseButton(page)).toHaveText('⌥⌘P');
  expect(await saved(page)).toEqual([]);
  await expect(alert(page)).toHaveCount(0);
});

test('the pause capture refuses the toggle shortcut', async ({ page }) => {
  await openSettings(page);
  await pauseButton(page).click();
  await page.keyboard.press('Meta+Alt+KeyD');
  await expect(alert(page)).toHaveText('That shortcut is the toggle shortcut.');
  await expect(pauseButton(page)).toHaveText('Press a shortcut…');
  expect(await saved(page)).toEqual([]);
});

test('the toggle capture refuses the pause shortcut', async ({ page }) => {
  await openSettings(page);
  await shortcutButton(page).click();
  await page.keyboard.press('Meta+Alt+KeyP');
  await expect(alert(page)).toHaveText('That shortcut is the pause shortcut.');
  await expect(shortcutButton(page)).toHaveText('Press a shortcut…');
  expect(await saved(page)).toEqual([]);
});

test('a pause key without ⌥ or ⌘, or one that cannot be a shortcut, is refused', async ({ page }) => {
  await openSettings(page);
  await pauseButton(page).click();
  await page.keyboard.press('d');
  await expect(alert(page)).toHaveText('A shortcut needs ⌥ or ⌘.');
  await expect(pauseButton(page)).toHaveText('Press a shortcut…');
  await page.keyboard.press('Meta+Alt+Digit1');
  await expect(alert(page)).toHaveText('That key cannot be a shortcut.');
  await expect(pauseButton(page)).toHaveText('Press a shortcut…');
  expect(await saved(page)).toEqual([]);
});

test('a pause shortcut that cannot be saved says why and keeps the saved one', async ({ page }) => {
  await openSettings(page, { fail: 'settings_set' });
  await pauseButton(page).click();
  await page.keyboard.press('Meta+Alt+KeyJ');
  await expect(alert(page)).toHaveText('Mock failure: settings_set');
  await expect(pauseButton(page)).toHaveText('⌥⌘P');
});

test('a pause shortcut on the toggle chord shows None and omits both attributes', async ({ page }) => {
  await openSettings(page, { toggleShortcut: 'Opt+Cmd+P' });
  const button = pauseButton(page);
  await expect(button).toHaveText('None');
  await expect(button).not.toHaveAttribute('aria-keyshortcuts', /.*/);
  await expect(button).not.toHaveAttribute('title', /.*/);
  await expect(button).toHaveAccessibleName('Pause shortcut: None');
  await button.click();
  await page.keyboard.press('Meta+Alt+KeyJ');
  await expect.poll(async () => (await saved(page)).at(-1)).toMatchObject({ pauseShortcut: 'Opt+Cmd+J' });
});

test('capturing the toggle adopts the pause shortcut the engine answered', async ({ page }) => {
  await openSettings(page, { toggleShortcut: 'Opt+Cmd+P' });
  await shortcutButton(page).click();
  await page.keyboard.press('Meta+Alt+KeyD');
  await expect(shortcutButton(page)).toHaveText('⌥⌘D');
  await expect(pauseButton(page)).toHaveText('⌥⌘P');
  await expect(pauseButton(page)).toHaveAttribute('aria-keyshortcuts', 'Alt+Meta+P');
});

const CAPTURES = [
  { name: 'toggle', find: shortcutButton, saved: '⌥⌘D', field: 'toggleShortcut' },
  { name: 'pause', find: pauseButton, saved: '⌥⌘P', field: 'pauseShortcut' },
] as const;

for (const { name, find, saved: shortcut, field } of CAPTURES) {
  test(`the ${name} capture reads keys when a click does not focus the button, as in WebKit`, async ({ page }) => {
    await openSettings(page);
    const target = find(page);
    await target.evaluate((el) => {
      el.addEventListener('mousedown', (e) => {
        e.preventDefault();
      });
    });
    await target.click();
    await expect(target).toBeFocused();
    await page.keyboard.press('Meta+Alt+KeyK');
    await expect(target).toHaveText('⌥⌘K');
    await expect.poll(async () => (await saved(page)).at(-1)).toMatchObject({ [field]: 'Opt+Cmd+K' });
  });

  test(`modifiers pressed one at a time leave the ${name} capture armed without an alert`, async ({ page }) => {
    await openSettings(page);
    const target = find(page);
    await target.click();
    for (const modifier of ['Alt', 'Meta', 'Control', 'Shift']) {
      await page.keyboard.down(modifier);
      await nextFrame(page);
      await expect(alert(page)).toHaveCount(0);
      await expect(target).toHaveText('Press a shortcut…');
      expect(await saved(page)).toEqual([]);
    }
    await page.keyboard.press('KeyK');
    await expect(target).toHaveText('⌃⌥⇧⌘K');
    await expect.poll(async () => (await saved(page)).at(-1)).toMatchObject({ [field]: 'Ctrl+Opt+Shift+Cmd+K' });
    for (const modifier of ['Shift', 'Control', 'Meta', 'Alt']) await page.keyboard.up(modifier);
    await expect(alert(page)).toHaveCount(0);
  });

  test(`the ${name} capture ends when its button loses focus`, async ({ page }) => {
    await openSettings(page);
    const target = find(page);
    await target.click();
    await page.keyboard.press('d');
    await expect(alert(page)).toBeVisible();
    await target.blur();
    await expect(target).toHaveText(shortcut);
    await expect(alert(page)).toHaveCount(0);
    await page.keyboard.press('Meta+Alt+KeyK');
    expect(await saved(page)).toEqual([]);
  });

  for (const dismissal of ['the Close button', 'an overlay click']) {
    test(`closing Settings with ${dismissal} ends the ${name} capture`, async ({ page }) => {
      await openSettings(page);
      await find(page).click();
      await expect(find(page)).toHaveText('Press a shortcut…');
      if (dismissal === 'the Close button') await modal(page).getByRole('button', { name: 'Close' }).click();
      else await page.mouse.click(5, await backdropY(page));
      await expect(modal(page)).toBeHidden();
      await button(page, 'Settings').click();
      await expect(find(page)).toHaveText(shortcut);
      expect(await saved(page)).toEqual([]);
    });
  }
}

test('clicking the other shortcut button moves the capture to it', async ({ page }) => {
  await openSettings(page);
  await shortcutButton(page).click();
  await page.keyboard.press('d');
  await expect(alert(page)).toBeVisible();
  await pauseButton(page).click();
  await expect(pauseButton(page)).toBeFocused();
  await expect(pauseButton(page)).toHaveText('Press a shortcut…');
  await expect(shortcutButton(page)).toHaveText('⌥⌘D');
  await expect(alert(page)).toHaveCount(0);
  await shortcutButton(page).click();
  await expect(shortcutButton(page)).toBeFocused();
  await expect(shortcutButton(page)).toHaveText('Press a shortcut…');
  await expect(pauseButton(page)).toHaveText('⌥⌘P');
  expect(await saved(page)).toEqual([]);
});

// ---- global shortcuts off while capturing ----------------------------------

function captureCalls(page: Page) {
  return page.evaluate(() => window.__mockBridge?.shortcutCaptures ?? []);
}

for (const { name, find, saved: shortcut } of CAPTURES) {
  test(`the ${name} capture turns the global shortcuts off, and back on once a key is captured`, async ({ page }) => {
    await openSettings(page);
    expect(await captureCalls(page)).toEqual([]);
    await find(page).click();
    await expect.poll(() => captureCalls(page)).toEqual([true]);
    await page.keyboard.press('Meta+Alt+KeyK');
    await expect.poll(() => captureCalls(page)).toEqual([true, false]);
  });

  test(`capturing the current ${name} shortcut ends the capture and turns the shortcuts back on`, async ({ page }) => {
    await openSettings(page);
    await find(page).click();
    await page.keyboard.press(`Meta+Alt+Key${shortcut.slice(-1)}`);
    await expect(find(page)).toHaveText(shortcut);
    await expect(alert(page)).toHaveCount(0);
    await expect.poll(() => captureCalls(page)).toEqual([true, false]);
  });

  test(`a refused key keeps the shortcuts off until Escape ends the ${name} capture`, async ({ page }) => {
    await openSettings(page);
    await find(page).click();
    await page.keyboard.press('d');
    await expect(alert(page)).toBeVisible();
    await expect.poll(() => captureCalls(page)).toEqual([true]);
    await page.keyboard.press('Escape');
    await expect.poll(() => captureCalls(page)).toEqual([true, false]);
  });

  test(`blurring the ${name} capture turns the shortcuts back on`, async ({ page }) => {
    await openSettings(page);
    await find(page).click();
    await find(page).blur();
    await expect.poll(() => captureCalls(page)).toEqual([true, false]);
  });

  for (const dismissal of ['the Close button', 'an overlay click']) {
    test(`closing Settings with ${dismissal} during the ${name} capture turns the shortcuts back on`, async ({ page }) => {
      await openSettings(page);
      await find(page).click();
      if (dismissal === 'the Close button') await modal(page).getByRole('button', { name: 'Close' }).click();
      else await page.mouse.click(5, await backdropY(page));
      await expect(modal(page)).toBeHidden();
      await expect.poll(() => captureCalls(page)).toEqual([true, false]);
    });
  }
}

for (const webkit of [false, true]) {
  test(`moving between the shortcut buttons leaves the shortcuts on after the last capture${webkit ? ', as in WebKit' : ''}`, async ({ page }) => {
    await openSettings(page);
    if (webkit) {
      for (const target of [shortcutButton(page), pauseButton(page)]) {
        await target.evaluate((el) => {
          el.addEventListener('mousedown', (e) => {
            e.preventDefault();
          });
        });
      }
    }
    await shortcutButton(page).click();
    await pauseButton(page).click();
    await expect.poll(() => captureCalls(page)).toEqual([true, false, true]);
    await shortcutButton(page).click();
    await expect.poll(() => captureCalls(page)).toEqual([true, false, true, false, true]);
    await page.keyboard.press('Escape');
    await expect.poll(() => captureCalls(page)).toEqual([true, false, true, false, true, false]);
  });
}

// ---- multi-engine speech model cards ---------------------------------------

function speechGroup(page: Page) {
  return modal(page).getByRole('radiogroup', { name: 'Speech model', exact: true });
}

function modelCard(page: Page, id: string) {
  return speechGroup(page).locator(`.engine[data-model="${id}"]`);
}

function modelRadio(page: Page, id: string) {
  return modelCard(page, id).getByRole('radio');
}

test('Speech model cards display catalog names, publishers, summaries and five comparison facts in catalog order above the folder control', async ({
  page,
}) => {
  await openSettings(page);
  const group = speechGroup(page);
  await expect(group).toBeVisible();
  const cards = group.locator('.engine');
  await expect(cards).toHaveCount(3);

  const expected = [
    {
      id: 'parakeet-tdt-0.6b-v3',
      name: 'Parakeet TDT 0.6B v3',
      by: 'NVIDIA',
      line: 'Fast and accurate, even on long dictations.',
      facts: ['6.3 in 100 words', '2.5× Whisper', '0.7 GB, 1.1 GB', '25 European', 'CC BY 4.0'],
      installed: true,
    },
    {
      id: 'qwen3-asr-1.7b',
      name: 'Qwen3-ASR 1.7B',
      by: 'Qwen',
      line: 'The most accurate. Slower, and needs more memory.',
      facts: ['5.6 in 100 words', '0.6× Whisper', '2.2 GB, 2.9 GB', '30', 'Apache 2.0'],
      installed: false,
    },
    {
      id: 'whisper-large-v3-turbo',
      name: 'Whisper large-v3-turbo',
      by: 'OpenAI',
      line: 'Understands the most languages.',
      facts: ['7.8 in 100 words', 'Baseline', '0.9 GB, 1.0 GB', '99', 'MIT'],
      installed: true,
    },
  ] as const;

  for (const [i, item] of expected.entries()) {
    const card = cards.nth(i);
    await expect(card).toHaveAttribute('data-model', item.id);
    await expect(card.locator('.name')).toHaveText(item.name);
    await expect(card.locator('.by')).toHaveText(item.by);
    await expect(card.locator('.line')).toHaveText(item.line);
    await expect(card.locator('.facts dt')).toHaveText(['Mistakes', 'Speed', 'Size, memory', 'Languages', 'Licence']);
    await expect(card.locator('.facts dd')).toHaveText([...item.facts]);
    if (item.installed) {
      await expect(card.getByRole('radio')).toBeEnabled();
      await expect(card.getByRole('button')).toHaveCount(0);
    } else {
      await expect(card.getByRole('radio')).toBeDisabled();
      await expect(card.getByRole('button', { name: /Download Qwen3-ASR 1\.7B/ })).toHaveText('Download Qwen3-ASR 1.7B 2.2 GB');
    }
  }

  // Mounted first in Speech model section, above the desktop-only Speech model folder control.
  const groupBox = await group.boundingBox();
  const folderBox = await modelGroup(page).boundingBox();
  expect(groupBox).not.toBeNull();
  expect(folderBox).not.toBeNull();
  expect((groupBox?.y ?? 0) + (groupBox?.height ?? 0)).toBeLessThanOrEqual(folderBox?.y ?? 0);
});

test('ordinary-open focus falls back to Close while loading, transfers on arrival, preserves user-moved focus, and supports keyboard navigation', async ({
  page,
}) => {
  await page.setViewportSize({ width: 520, height: 380 });
  await open(page, { hold: 'speech_models' });
  await button(page, 'Settings').click();
  await expect(closeButton(page)).toBeFocused();
  await expect(modelRadio(page, 'whisper-large-v3-turbo')).toBeDisabled();
  await expect(modelRadio(page, 'whisper-large-v3-turbo')).not.toBeChecked();
  expect(await settingsBody(page).evaluate((el) => el.scrollHeight > el.clientHeight)).toBe(true);
  expect(await settingsScrollTop(page)).toBe(0);
  await expectSettingsTopInScrollport(page);

  // Delayed catalog arrival transfers fallback focus to the checked verified radio without shifting scroll.
  await release(page, 'speech_models');
  await expect(modelRadio(page, 'whisper-large-v3-turbo')).toBeChecked();
  await expect(modelRadio(page, 'whisper-large-v3-turbo')).toBeFocused();
  expect(await settingsScrollTop(page)).toBe(0);
  await expectSettingsTopInScrollport(page);

  // Keyboard navigation inside the Speech model radiogroup switches installed models.
  await page.keyboard.press('ArrowUp');
  await expect(modelRadio(page, 'parakeet-tdt-0.6b-v3')).toBeChecked();
  await expect(modelRadio(page, 'parakeet-tdt-0.6b-v3')).toBeFocused();

  // Reopen with delayed catalog while the same open request is already in flight: overlapping open coalesces to one request.
  await page.keyboard.press('Escape');
  await nextFrame(page);
  await hold(page, 'speech_models');
  const beforeCoalesce = await page.evaluate(() => window.__mockBridge?.speechModelListings ?? 0);
  await button(page, 'Settings').click();
  await expect(closeButton(page)).toBeFocused();
  expect(await settingsScrollTop(page)).toBe(0);
  await page.keyboard.press('Escape');
  await nextFrame(page);
  await button(page, 'Settings').click();
  await expect(closeButton(page)).toBeFocused();
  expect(await settingsScrollTop(page)).toBe(0);
  expect(await page.evaluate(() => window.__mockBridge?.speechModelListings ?? 0)).toBe(beforeCoalesce + 1);
  await copySoundSwitch(page).focus();
  await expect(copySoundSwitch(page)).toBeFocused();
  await release(page, 'speech_models');
  await expect(modelRadio(page, 'parakeet-tdt-0.6b-v3')).toBeChecked();
  await expect(copySoundSwitch(page)).toBeFocused();

  // Reopen after scrolling down, then scroll mid-load while Close keeps focus: release preserves the user's scroll offset.
  await page.keyboard.press('Escape');
  await nextFrame(page);
  await hold(page, 'speech_models');
  await button(page, 'Settings').click();
  await expect(closeButton(page)).toBeFocused();
  expect(await settingsScrollTop(page)).toBe(0);
  await settingsBody(page).evaluate((el) => {
    el.scrollTop = 120;
  });
  const midLoadScroll = await settingsScrollTop(page);
  expect(midLoadScroll).toBeGreaterThan(0);
  await release(page, 'speech_models');
  await expect(modelRadio(page, 'parakeet-tdt-0.6b-v3')).toBeChecked();
  await expect(modelRadio(page, 'parakeet-tdt-0.6b-v3')).toBeFocused();
  expect(await settingsScrollTop(page)).toBe(midLoadScroll);
});

async function clickCenter(page: Page, target: ReturnType<Page['locator']>): Promise<void> {
  await target.scrollIntoViewIfNeeded();
  const box = await target.boundingBox();
  expect(box).not.toBeNull();
  if (box === null) throw new Error('missing target bounding box');
  await page.mouse.click(box.x + box.width / 2, box.y + box.height / 2);
}

test('choosing an installed speech model card persists across reopening Settings', async ({ page }) => {
  await openSettings(page);
  const parakeetCard = modelCard(page, 'parakeet-tdt-0.6b-v3');
  const parakeetRadio = modelRadio(page, 'parakeet-tdt-0.6b-v3');
  const qwenCard = modelCard(page, 'qwen3-asr-1.7b');
  const qwenRadio = modelRadio(page, 'qwen3-asr-1.7b');
  const whisperCard = modelCard(page, 'whisper-large-v3-turbo');
  const whisperRadio = modelRadio(page, 'whisper-large-v3-turbo');

  await expect(whisperRadio).toBeChecked();
  await expect(whisperCard).toHaveClass(/\bon\b/);
  await expect(parakeetRadio).toHaveAccessibleName('Parakeet TDT 0.6B v3 NVIDIA');
  await expect(qwenRadio).toHaveAccessibleName('Qwen3-ASR 1.7B Qwen');
  await expect(whisperRadio).toHaveAccessibleName('Whisper large-v3-turbo OpenAI');

  // Stretched hit area with pointer cursor appears only on available cards.
  const parakeetAfter = await parakeetCard.locator('.pick').evaluate((el) => {
    const s = getComputedStyle(el, '::after');
    return { content: s.content, cursor: s.cursor };
  });
  expect(parakeetAfter).toEqual({ content: '""', cursor: 'pointer' });
  const qwenAfterContent = await qwenCard.locator('.pick').evaluate((el) => getComputedStyle(el, '::after').content);
  expect(qwenAfterContent).toBe('none');

  // Clicking the summary line (.line) on installed Parakeet selects it.
  await clickCenter(page, parakeetCard.locator('.line'));
  await expect(parakeetRadio).toBeChecked();
  await expect(whisperRadio).not.toBeChecked();
  await expect(parakeetCard).toHaveClass(/\bon\b/);
  await expect(whisperCard).not.toHaveClass(/\bon\b/);
  await expect
    .poll(async () => ((await saved(page)).at(-1) as { speechModel?: string } | undefined)?.speechModel)
    .toBe('parakeet-tdt-0.6b-v3');

  // Clicking the comparison facts (.facts) on installed Whisper selects it.
  await clickCenter(page, whisperCard.locator('.facts'));
  await expect(whisperRadio).toBeChecked();
  await expect(parakeetRadio).not.toBeChecked();
  await expect(whisperCard).toHaveClass(/\bon\b/);
  await expect(parakeetCard).not.toHaveClass(/\bon\b/);
  await expect
    .poll(async () => ((await saved(page)).at(-1) as { speechModel?: string } | undefined)?.speechModel)
    .toBe('whisper-large-v3-turbo');

  // Clicking inside the card padding on installed Parakeet selects it, and reopening preserves the last choice.
  await parakeetCard.scrollIntoViewIfNeeded();
  const parakeetBox = await parakeetCard.boundingBox();
  expect(parakeetBox).not.toBeNull();
  if (parakeetBox === null) throw new Error('missing Parakeet card bounding box');
  await page.mouse.click(parakeetBox.x + 6, parakeetBox.y + parakeetBox.height - 5);
  await expect(parakeetRadio).toBeChecked();
  await expect(whisperRadio).not.toBeChecked();
  await expect(parakeetCard).toHaveClass(/\bon\b/);
  await expect
    .poll(async () => ((await saved(page)).at(-1) as { speechModel?: string } | undefined)?.speechModel)
    .toBe('parakeet-tdt-0.6b-v3');

  await page.keyboard.press('Escape');
  await nextFrame(page);
  await button(page, 'Settings').click();
  await expect(parakeetRadio).toBeChecked();
  await expect(parakeetRadio).toBeFocused();
});

test('a retargeted model becomes checked only after verified promotion, including pending 100%, failure and explicit retry', async ({
  page,
}) => {
  await openSettings(page, { fail: 'download' });
  const qwenCard = modelCard(page, 'qwen3-asr-1.7b');
  const qwenRadio = modelRadio(page, 'qwen3-asr-1.7b');
  const whisperRadio = modelRadio(page, 'whisper-large-v3-turbo');

  await expect(whisperRadio).toBeChecked();
  await expect(qwenRadio).toBeDisabled();

  // Clicking the body of the missing Qwen card does nothing (no overlay, no settings_set).
  const savedBeforeBodyClick = await saved(page);
  await qwenCard.locator('.line').click();
  expect(await saved(page)).toEqual(savedBeforeBodyClick);
  await expect(whisperRadio).toBeChecked();
  await expect(qwenRadio).toBeDisabled();
  await expect(qwenRadio).not.toBeChecked();

  // Retarget via Download button: clears previous check, fails at step 3, leaves Qwen disabled and unchecked.
  await qwenCard.getByRole('button', { name: /Download Qwen3-ASR 1\.7B/ }).click();
  await expect(alert(page)).toHaveText('Could not download the speech model: the connection was reset.');
  await expect(whisperRadio).not.toBeChecked();
  await expect(qwenRadio).toBeDisabled();
  await expect(qwenRadio).not.toBeChecked();
  const retryBtn = modal(page).getByRole('button', { name: 'Retry download', exact: true });
  await expect(retryBtn).toBeVisible();

  // Explicit retry refuses cleanly if engine reports ModelBusy, then succeeds once idle.
  await page.evaluate(() => {
    window.__mockBridge?.setSpeechBusy(true);
  });
  await retryBtn.click();
  await expect(alert(page)).toHaveText('The speech model is busy.');
  await page.evaluate(() => {
    window.__mockBridge?.setSpeechBusy(false);
  });

  // Explicit retry uses act('downloadModel') (no extra settingsSet) and holds at 100% before verification.
  const savedBeforeRetry = (await saved(page)).length;
  await hold(page, 'download_verify');
  await qwenCard.getByRole('button', { name: /Download Qwen3-ASR 1\.7B/ }).click();
  const bar = qwenCard.getByRole('progressbar', { name: 'Downloading Qwen3-ASR 1.7B' });
  await expect(bar).toHaveAttribute('aria-valuenow', '100');
  await expect(qwenCard.locator('.pct')).toHaveText('100%');
  await expect(qwenRadio).toBeDisabled();
  await expect(qwenRadio).not.toBeChecked();
  expect((await saved(page)).length).toBe(savedBeforeRetry);
  expect(await page.evaluate(() => [...(window.__mockBridge?.acts ?? [])])).toContain('downloadModel');

  // Releasing verification promotes Qwen: radio enables and checks.
  await release(page, 'download_verify');
  await expect(bar).toHaveCount(0);
  await expect(qwenRadio).toBeEnabled();
  await expect(qwenRadio).toBeChecked();
  await expect(qwenCard).toHaveClass(/\bon\b/);
  await expect(alert(page)).toHaveCount(0);
});

test('retrying a failed missing effective model via its card Download button calls downloadModel', async ({ page }) => {
  await openSettings(page, { fail: 'download' });
  const qwenCard = modelCard(page, 'qwen3-asr-1.7b');
  await qwenCard.getByRole('button', { name: /Download Qwen3-ASR 1\.7B/ }).click();
  await expect(alert(page)).toHaveText('Could not download the speech model: the connection was reset.');
  const savedBefore = (await saved(page)).length;
  await qwenCard.getByRole('button', { name: /Download Qwen3-ASR 1\.7B/ }).click();
  await expect(modelRadio(page, 'qwen3-asr-1.7b')).toBeChecked();
  expect((await saved(page)).length).toBe(savedBefore);
  expect(await page.evaluate(() => [...(window.__mockBridge?.acts ?? [])])).toContain('downloadModel');
});

test('Settings disables speech model switching while recording, paused, transcribing or downloading, and handles engine ModelBusy after an idle start', async ({
  page,
}) => {
  await open(page);
  await press(page, 'New', 'Record');
  await button(page, 'Settings').click();
  await expect(modelRadio(page, 'whisper-large-v3-turbo')).toBeChecked();
  await expect(modelRadio(page, 'whisper-large-v3-turbo')).toBeDisabled();
  await expect(modelRadio(page, 'parakeet-tdt-0.6b-v3')).toBeDisabled();
  await expect(modelCard(page, 'qwen3-asr-1.7b').getByRole('button')).toBeDisabled();
  await expect(closeButton(page)).toBeFocused();

  // Clicking the body of an otherwise installed card while recording does nothing.
  const savedBeforeRecordingClick = await saved(page);
  await modelCard(page, 'parakeet-tdt-0.6b-v3').locator('.line').click();
  expect(await saved(page)).toEqual(savedBeforeRecordingClick);
  await expect(modelRadio(page, 'whisper-large-v3-turbo')).toBeChecked();
  await expect(modelRadio(page, 'parakeet-tdt-0.6b-v3')).not.toBeChecked();

  await page.keyboard.press('Escape');
  await nextFrame(page);
  await press(page, 'Pause');
  await button(page, 'Settings').click();
  await expect(modelRadio(page, 'parakeet-tdt-0.6b-v3')).toBeDisabled();

  await page.keyboard.press('Escape');
  await nextFrame(page);
  await press(page, 'Resume');
  await hold(page, 'transcribe');
  await press(page, 'Done');
  await button(page, 'Settings').click();
  await expect(modelRadio(page, 'parakeet-tdt-0.6b-v3')).toBeDisabled();
  await release(page, 'transcribe');
  await expect(modelRadio(page, 'parakeet-tdt-0.6b-v3')).toBeEnabled();

  // Engine ModelBusy refusal after an apparently idle start keeps the saved model unchanged.
  await page.evaluate(() => {
    window.__mockBridge?.setSpeechBusy(true);
  });
  await modelRadio(page, 'parakeet-tdt-0.6b-v3').click();
  await expect(alert(page)).toHaveText('The speech model is busy.');
  await expect(modelRadio(page, 'whisper-large-v3-turbo')).toBeChecked();
  await expect(modelRadio(page, 'parakeet-tdt-0.6b-v3')).not.toBeChecked();
  await page.evaluate(() => {
    window.__mockBridge?.setSpeechBusy(false);
  });
});

test('model-folder change invalidates verified cards immediately and refreshes from the new folder, and catalog failure recovers via Retry', async ({
  page,
}) => {
  await openSettings(page, { picked: PICKED_MODEL });
  await expect(modelRadio(page, 'whisper-large-v3-turbo')).toBeChecked();

  await page.evaluate((folder) => {
    window.__mockBridge?.setFolderModels(folder, ['parakeet-tdt-0.6b-v3']);
  }, PICKED_MODEL);
  await hold(page, 'speech_models');
  await modelBrowse(page).click();

  // While the new folder's catalog is loading, previous cards are immediately invalidated.
  await expect(modelRadio(page, 'whisper-large-v3-turbo')).toBeDisabled();
  await expect(modelRadio(page, 'whisper-large-v3-turbo')).not.toBeChecked();
  await expect(modelRadio(page, 'parakeet-tdt-0.6b-v3')).toBeDisabled();

  await release(page, 'speech_models');
  await expect(modelRadio(page, 'parakeet-tdt-0.6b-v3')).toBeEnabled();
  await expect(modelRadio(page, 'whisper-large-v3-turbo')).toBeDisabled();
  await expect(modelCard(page, 'whisper-large-v3-turbo').getByRole('button', { name: /Download Whisper/ })).toBeVisible();
  await modelRadio(page, 'parakeet-tdt-0.6b-v3').click();
  await expect(modelRadio(page, 'parakeet-tdt-0.6b-v3')).toBeChecked();

  // Recoverable catalog load error keeps comparison facts usable with unavailable actions until Retry succeeds.
  await page.keyboard.press('Escape');
  await nextFrame(page);
  await page.evaluate(() => {
    window.__mockBridge?.setFail('speech_models');
  });
  await button(page, 'Settings').click();
  await expect(alert(page)).toHaveText('Mock failure: speech_models');
  await expect(modelCard(page, 'parakeet-tdt-0.6b-v3').locator('.facts dd').first()).toHaveText('6.3 in 100 words');
  await expect(modelRadio(page, 'parakeet-tdt-0.6b-v3')).toBeDisabled();
  await expect(speechGroup(page).getByRole('button')).toHaveCount(0);

  await page.evaluate(() => {
    window.__mockBridge?.setFail(null);
  });
  await modal(page).getByRole('button', { name: 'Retry', exact: true }).click();
  await expect(alert(page)).toHaveCount(0);
  await expect(modelRadio(page, 'parakeet-tdt-0.6b-v3')).toBeEnabled();
});

test('selecting an installed speech model shows checked radio and card highlight before settings_set resolves and rolls back cleanly on generic refusal and ModelBusy without layout shift', async ({
  page,
}) => {
  await openSettings(page);
  const whisperCard = modelCard(page, 'whisper-large-v3-turbo');
  const whisperRadio = modelRadio(page, 'whisper-large-v3-turbo');
  const parakeetCard = modelCard(page, 'parakeet-tdt-0.6b-v3');
  const parakeetRadio = modelRadio(page, 'parakeet-tdt-0.6b-v3');
  const qwenCard = modelCard(page, 'qwen3-asr-1.7b');
  const qwenRadio = modelRadio(page, 'qwen3-asr-1.7b');

  await expect(whisperRadio).toBeChecked();
  await expect(whisperCard).toHaveClass(/\bon\b/);

  // 1. Pre-reply optimistic check & card highlight while settings_set is held.
  await hold(page, 'settings_set');
  await parakeetRadio.click();
  await expect(parakeetRadio).toBeChecked();
  await expect(parakeetCard).toHaveClass(/\bon\b/);
  await expect(whisperRadio).not.toBeChecked();
  await expect(whisperCard).not.toHaveClass(/\bon\b/);
  await expect(parakeetRadio).toBeDisabled();

  await release(page, 'settings_set');
  await expect(parakeetRadio).toBeEnabled();
  await expect(parakeetRadio).toBeChecked();
  await expect(parakeetCard).toHaveClass(/\bon\b/);
  await expect(alert(page)).toHaveCount(0);

  // 2. Generic settings_set refusal rolls back to latest authoritative radio with settingsError.
  await hold(page, 'settings_set');
  await page.evaluate(() => {
    window.__mockBridge?.setFail('settings_set');
  });
  await whisperRadio.click();
  await expect(whisperRadio).toBeChecked();
  await expect(whisperCard).toHaveClass(/\bon\b/);
  await expect(parakeetRadio).not.toBeChecked();

  await release(page, 'settings_set');
  await expect(alert(page)).toHaveText('Mock failure: settings_set');
  await expect(parakeetRadio).toBeChecked();
  await expect(parakeetCard).toHaveClass(/\bon\b/);
  await expect(whisperRadio).not.toBeChecked();
  await expect(whisperCard).not.toHaveClass(/\bon\b/);
  await page.evaluate(() => {
    window.__mockBridge?.setFail(null);
  });

  // 3. ModelBusy refusal shows exact error in reserved status row, rolls back, and never shifts the cards.
  await expectNoShift(page, speechGroup(page), async () => {
    await hold(page, 'settings_set');
    await page.evaluate(() => {
      window.__mockBridge?.setSpeechBusy(true);
    });
    await whisperRadio.click();
    await expect(whisperRadio).toBeChecked();
    await expect(whisperCard).toHaveClass(/\bon\b/);
    await release(page, 'settings_set');
    await expect(alert(page)).toHaveText('The speech model is busy.');
    await expect(parakeetRadio).toBeChecked();
    await expect(parakeetCard).toHaveClass(/\bon\b/);
    await expect(whisperRadio).not.toBeChecked();
    await expect(whisperCard).not.toHaveClass(/\bon\b/);
  });
  await page.evaluate(() => {
    window.__mockBridge?.setSpeechBusy(false);
  });

  // 4. Uninstalled Download keeps Qwen disabled and unchecked even while settings_set is held.
  await hold(page, 'settings_set');
  await qwenCard.getByRole('button', { name: /Download Qwen3-ASR 1\.7B/ }).click();
  await expect(parakeetRadio).toBeChecked();
  await expect(parakeetCard).toHaveClass(/\bon\b/);
  await expect(qwenRadio).toBeDisabled();
  await expect(qwenRadio).not.toBeChecked();
  await expect(qwenCard).not.toHaveClass(/\bon\b/);
  await release(page, 'settings_set');
  await expect(qwenRadio).toBeChecked();
});

test('Settings switches at 840px of scroll-body content width and caps at 960px', async ({ page }) => {
  await page.setViewportSize({ width: 900, height: 560 });
  await openSettings(page);
  await page.addStyleTag({ content: '#settings .settings-body::-webkit-scrollbar { width: 0 }' });
  const body = settingsBody(page);
  const grid = body.locator(':scope > .settings-cols');
  const width = () => grid.evaluate((el) => el.getBoundingClientRect().width);
  for (const contentWidth of [839, 840, 841]) {
    const viewport = page.viewportSize();
    if (viewport === null) throw new Error('missing Settings viewport');
    await page.setViewportSize({ ...viewport, width: viewport.width + contentWidth - await width() });
    expect(await width()).toBe(contentWidth);
    await expect(grid).toHaveCSS('display', contentWidth < 840 ? 'flex' : 'grid');
    const [left, right] = await grid.locator(':scope > .settings-col').evaluateAll((els) => els.map((el) => {
      const { x, y, bottom, right, width } = el.getBoundingClientRect();
      return { x, y, bottom, right, width };
    }));
    if (!left || !right) throw new Error('missing Settings columns');
    if (contentWidth < 840) {
      expect(left.x).toBe(right.x);
      expect(right.y).toBeGreaterThan(left.bottom);
    } else {
      expect(left.y).toBe(right.y);
      expect(right.x - left.right).toBe(24);
      expect(left.width).toBeCloseTo((contentWidth - 24) * 0.6, 1);
      expect(right.width).toBeCloseTo((contentWidth - 24) * 0.4, 1);
    }
  }
  await page.setViewportSize({ width: 1440, height: 900 });
  expect((await modal(page).boundingBox())?.width).toBe(960);
});

test.describe('speech model facts at desktop widths', () => {

  for (const classicScrollbar of [false, true]) {
    test(`fit with scrollbar gutter ${classicScrollbar}`, async ({ page }) => {
      await page.setViewportSize({ width: 760, height: 560 });
      await openSettings(page);
      await expect(speechGroup(page).locator('input:checked')).toHaveCount(1);
      await page.evaluate(async () => { await document.fonts.ready; });
      await page.addStyleTag({
        content: `#settings .settings-body::-webkit-scrollbar { width: ${classicScrollbar ? 15 : 0}px; }
          #settings .settings-body::-webkit-scrollbar-thumb { background: gray; }`,
      });
      const cards = speechGroup(page).locator('.engine');
      await expect(cards).toHaveCount(3);
      for (const width of [760, 900, 1024, 1440]) {
        await page.setViewportSize({ width, height: 560 });
        expect(await settingsBody(page).evaluate((el) => el.getBoundingClientRect().width - el.clientWidth)).toBe(classicScrollbar ? 15 : 0);
        const overflow = await cards.evaluateAll((els) => els.flatMap((card) => {
          const edge = card.getBoundingClientRect().right;
          return [...card.querySelectorAll('*')]
            .filter((child) => child.getClientRects().length > 0 && child.getBoundingClientRect().right > edge + 0.5)
            .map((child) => child.outerHTML);
        }));
        expect(overflow, `${width}px viewport`).toEqual([]);
        for (const card of await cards.all()) {
          const facts = card.locator('.facts');
          const values = facts.locator('dd');
          await expect(facts).toHaveCSS('font-family', /Commit Mono/);
          await expect(facts.locator('dt').first()).toHaveCSS('font-family', /Instrument Sans/);
          await expect(values.last()).toHaveCSS('text-overflow', 'ellipsis');
          await expect(values.last()).toHaveCSS('overflow', 'hidden');
          await expect(values.last()).toHaveCSS('white-space', 'nowrap');
          if (width === 760) {
            await expect(facts).toHaveCSS('font-size', '11px');
            await expect(facts.locator('dt').first()).toHaveCSS('font-size', '11px');
            expect(await values.evaluateAll((els) => new Set(els.map((el) => el.getBoundingClientRect().top)).size)).toBe(1);
            expect(await facts.evaluate((el) => getComputedStyle(el).gridTemplateColumns.split(' ').length)).toBe(5);
          }
        }
      }
    });
  }
});

function autoPaste(page: Page) {
  return page.getByRole('checkbox', { name: 'Paste automatically', exact: true });
}

function accessibilityButton(page: Page) {
  return page.getByRole('button', { name: 'Open Accessibility…', exact: true });
}

async function refocusWithAccess(page: Page, granted: boolean): Promise<void> {
  await page.evaluate((on) => {
    window.__mockBridge?.setAccessibility(on);
    window.dispatchEvent(new Event('focus'));
  }, granted);
}

test('auto-paste uses the committed toggle glyphs during capture and shortcut saves', async ({ page }) => {
  await openSettings(page);
  const paste = autoPaste(page);
  const toggle = shortcutButton(page);
  const description = (glyphs: string) => `Finish with ${glyphs} to paste at the cursor in another app.`;
  await expect(paste).toHaveAccessibleDescription(description('⌥⌘D'));
  await hold(page, 'settings_set');
  await toggle.click();
  await expect(toggle).toHaveText('Press a shortcut…');
  await expect(paste).toHaveAccessibleDescription(description('⌥⌘D'));
  await page.keyboard.press('Meta+Alt+KeyK');
  await expect(toggle).toHaveText('⌥⌘K');
  await expect(paste).toHaveAccessibleDescription(description('⌥⌘D'));
  await release(page, 'settings_set');
  await expect(paste).toHaveAccessibleDescription(description('⌥⌘K'));

  await page.evaluate(() => window.__mockBridge?.setFail('settings_set'));
  await hold(page, 'settings_set');
  await toggle.click();
  await page.keyboard.press('Meta+Alt+KeyL');
  await expect(toggle).toHaveText('⌥⌘L');
  await expect(paste).toHaveAccessibleDescription(description('⌥⌘K'));
  await release(page, 'settings_set');
  await expect(alert(page)).toHaveText('Mock failure: settings_set');
  await expect(toggle).toHaveText('⌥⌘K');
  await expect(paste).toHaveAccessibleDescription(description('⌥⌘K'));
});

test('auto-paste survives reopening, unrelated saves and a rejected change', async ({ page }) => {
  await openSettings(page);
  const paste = autoPaste(page);
  await expect(paste).not.toBeChecked();
  await paste.check();
  const dialog = page.getByRole('dialog', { name: 'Settings' });
  await dialog.getByRole('button', { name: 'Close', exact: true }).click();
  await expect(dialog).not.toBeVisible();
  await button(page, 'Settings').click();
  await expect(paste).toBeChecked();
  const pop = page.getByRole('switch', { name: 'Play a sound when recording starts and when the transcript is copied' });
  await pop.uncheck();
  await expect.poll(async () => (await saved(page)).at(-1)).toMatchObject({ copySound: false, autoPaste: true });
  await hold(page, 'settings_set');
  await page.evaluate(() => window.__mockBridge?.setFail('settings_set'));
  await paste.uncheck();
  await expect(paste).not.toBeChecked();
  await release(page, 'settings_set');
  await expect(alert(page)).toHaveText('Mock failure: settings_set');
  await expect(paste).toBeChecked();
  await page.evaluate(() => window.__mockBridge?.setFail(null));
  await pop.check();
  await expect.poll(async () => (await saved(page)).at(-1)).toMatchObject({ copySound: true, autoPaste: true });
});

for (const width of [760, 960]) {
  test(`auto-paste reserves its permission row at ${width}px and only opens it on request`, async ({ page }) => {
    await page.setViewportSize({ width, height: width === 760 ? 560 : 640 });
    await openSettings(page, { fail: 'accessibility_open' });
    const pause = page.getByRole('button', { name: 'Pause shortcut' });
    const paste = autoPaste(page);
    const pop = page.getByRole('switch', { name: 'Play a sound when recording starts and when the transcript is copied' });
    const access = accessibilityButton(page);
    const opens = () => page.evaluate(() => window.__mockBridge?.accessibilityOpens);
    await expect(paste).not.toBeChecked();
    await expect(access).toHaveCount(0);
    expect(await page.evaluate(() => window.__mockBridge?.accessibilityReads)).toBe(0);
    await pop.scrollIntoViewIfNeeded();

    await expectNoShift(page, pause, async () => {
      await expectNoShift(page, pop, async () => {
        await paste.check();
        await expect(access).toBeVisible();
        await expect(page.getByText('Allow Scriber to paste.', { exact: true })).toBeVisible();
      });
    });
    const tops = await Promise.all([pause, paste, pop].map(async (control) => (await control.boundingBox())?.y ?? 0));
    expect(tops).toEqual([...tops].sort((a, b) => a - b));
    expect(new Set(tops).size).toBe(3);
    expect(await opens()).toBe(0);
    await access.click();
    await expect(alert(page)).toHaveText('Mock failure: accessibility_open');
    expect(await opens()).toBe(1);

    await expectNoShift(page, pause, async () => {
      await expectNoShift(page, pop, async () => {
        await refocusWithAccess(page, true);
        await expect(access).toHaveCount(0);
      });
    });
    await refocusWithAccess(page, false);
    await expect(access).toBeVisible();
    expect(await opens()).toBe(1);
    await page.getByRole('dialog', { name: 'Settings' }).getByRole('button', { name: 'Close', exact: true }).click();
    const reads = await page.evaluate(() => window.__mockBridge?.accessibilityReads ?? 0);
    await button(page, 'Settings').click();
    await expect(access).toBeVisible();
    expect(await page.evaluate(() => window.__mockBridge?.accessibilityReads ?? 0)).toBeGreaterThan(reads);
    expect(await opens()).toBe(1);
  });
}

test('a permission reply after disabling auto-paste leaves the reserved row empty', async ({ page }) => {
  await openSettings(page, { autoPaste: 'on', accessibility: 'granted' });
  const paste = autoPaste(page);
  const access = accessibilityButton(page);
  await expect(paste).toBeChecked();
  await hold(page, 'accessibility_status');
  await refocusWithAccess(page, false);
  await paste.uncheck();
  await release(page, 'accessibility_status');
  await expect(access).toHaveCount(0);
});

test('a paste permission that cannot be read offers nothing to open', async ({ page }) => {
  await openSettings(page, { autoPaste: 'on', fail: 'accessibility_status' });
  await expect.poll(() => page.evaluate(() => window.__mockBridge?.accessibilityReads)).toBeGreaterThan(0);
  await expect(modal(page).getByRole('checkbox', { name: 'Paste automatically' })).toBeChecked();
  await expect(modal(page).getByRole('button', { name: 'Open Accessibility…' })).toHaveCount(0);
});

test('a shortcut button that is not capturing saves nothing for a key press', async ({ page }) => {
  await openSettings(page);
  for (const name of [/^Toggle dictation shortcut/, /^Pause shortcut/]) {
    await modal(page).getByRole('button', { name }).focus();
    await page.keyboard.press('Meta+Alt+KeyK');
  }
  await expect(shortcutButton(page)).toHaveText('⌥⌘D');
  expect(await saved(page)).toEqual([]);
});
