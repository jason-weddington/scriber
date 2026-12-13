import { expect, test } from './fixtures';

import { button, expectEveryItemReachable, open, press } from './helpers';

// The one container that holds a variable amount of content is the
// transcript. Filled far past the window at its minimum size, it scrolls
// inside itself and the controls stay in view.
test('a long transcript scrolls inside its box and the controls stay put', async ({ page }) => {
  await page.setViewportSize({ width: 520, height: 380 });
  await open(page, { long: '1' });
  await press(page, 'New', 'Record', 'Pause', 'Resume', 'Pause', 'Resume', 'Done');
  const transcript = page.getByRole('textbox', { name: 'Transcript' });
  await expect(transcript).toHaveValue(/part 3 of the dictation\.$/);
  const overflow = await transcript.evaluate((el) => el.scrollHeight - el.clientHeight);
  expect(overflow, 'the text overflows the box').toBeGreaterThan(100);
  for (const name of ['New', 'Copy', 'Discard']) {
    await expect(button(page, name)).toBeInViewport({ ratio: 1 });
  }
  await expect(transcript).toBeInViewport();
  const fits = await page.evaluate(() => document.documentElement.scrollHeight <= window.innerHeight);
  expect(fits, 'the window itself never scrolls').toBe(true);
});

// With the library drawer open (the default) at the minimum window size, the
// recorder takes the rest of the width: its controls wrap and the transcript
// shrinks, and neither way does the window scroll.
test('at the minimum wide size with the drawer open the controls stay in view and nothing scrolls the window', async ({ page }) => {
  await page.setViewportSize({ width: 620, height: 380 });
  await open(page, { library: '30', long: '1' });
  await expect(page.getByRole('navigation', { name: 'Recordings' })).toBeVisible();
  await press(page, 'New', 'Record', 'Pause', 'Resume', 'Done');
  await expect(page.getByRole('textbox', { name: 'Transcript' })).toHaveValue(/part 2 of the dictation\.$/);
  for (const name of ['New', 'Copy', 'Discard']) {
    await expect(button(page, name)).toBeInViewport({ ratio: 1 });
  }
  const fits = await page.evaluate(
    () =>
      document.documentElement.scrollHeight <= window.innerHeight && document.documentElement.scrollWidth <= window.innerWidth,
  );
  expect(fits, 'no vertical or horizontal window scroll').toBe(true);
});

test('Copy sits inside the box, clear of the text, and stays put while the text scrolls', async ({ page }) => {
  await page.setViewportSize({ width: 620, height: 380 });
  await open(page, { long: '1' });
  await press(page, 'New', 'Record', 'Pause', 'Resume', 'Pause', 'Resume', 'Done');
  const transcript = page.getByRole('textbox', { name: 'Transcript' });
  await expect(transcript).toHaveValue(/part 3 of the dictation\.$/);
  expect(await transcript.evaluate((el) => el.scrollHeight - el.clientHeight)).toBeGreaterThan(100);
  const box = await transcript.boundingBox();
  const copy = await button(page, 'Copy').boundingBox();
  if (box === null || copy === null) throw new Error('no boxes');
  expect(copy.x).toBeGreaterThanOrEqual(box.x);
  expect(copy.y).toBeGreaterThanOrEqual(box.y);
  expect(copy.x + copy.width).toBeLessThanOrEqual(box.x + box.width);
  expect(copy.y + copy.height).toBeLessThanOrEqual(box.y + box.height);
  const textRight = await transcript.evaluate((el) => {
    const rect = el.getBoundingClientRect();
    return rect.left + el.clientLeft + el.clientWidth - parseFloat(getComputedStyle(el).paddingRight);
  });
  expect(copy.x).toBeGreaterThanOrEqual(textRight);
  await transcript.evaluate((el) => {
    el.scrollTop = el.scrollHeight;
  });
  expect(await transcript.evaluate((el) => el.scrollTop)).toBeGreaterThan(0);
  expect(await button(page, 'Copy').boundingBox()).toEqual(copy);
});

test('every control in Settings is reachable inside the modal scroll body at a constrained height', async ({ page }) => {
  await page.setViewportSize({ width: 620, height: 260 });
  await open(page);
  await button(page, 'Settings').click();
  const body = page.locator('#settings .settings-body');
  await expect(body).toBeVisible();
  const shrinks = await body.locator(':scope > *').evaluateAll((els) => els.map((el) => getComputedStyle(el).flexShrink));
  expect(shrinks.length).toBeGreaterThan(0);
  expect(shrinks.every((s) => s === '0'), 'every .settings-body direct child must resist flex-shrink').toBe(true);
  for (const id of ['#silence-split', '#cleanup-model', '#summary-model']) {
    const trigger = page.locator(id);
    await trigger.scrollIntoViewIfNeeded();
    const box = await trigger.boundingBox();
    expect(box, `${id} bounding box`).not.toBeNull();
    expect(box?.height ?? 0, `${id} desktop trigger height >= 32 px`).toBeGreaterThanOrEqual(32);
    expect(
      await trigger.evaluate((el) => el.scrollHeight <= el.clientHeight + 1),
      `${id} must not clip vertically`,
    ).toBe(true);
  }
  await expectEveryItemReachable(body.locator(':scope > :not(.engines), :scope > .engines > .engine'), {
    container: body,
    checkAll: true,
  });
  const fits = await page.evaluate(
    () =>
      document.documentElement.scrollHeight <= window.innerHeight && document.documentElement.scrollWidth <= window.innerWidth,
  );
  expect(fits, 'the window itself never scrolls').toBe(true);
});

test('every speech model card is reachable inside the constrained Settings scroll body', async ({ page }) => {
  await page.setViewportSize({ width: 620, height: 260 });
  await open(page);
  await button(page, 'Settings').click();
  const body = page.locator('#settings .settings-body');
  const cards = page.locator('#settings .engine');
  await expect(cards).toHaveCount(3);
  await expectEveryItemReachable(cards, { minItems: 3, container: body, checkAll: true });
  const fits = await page.evaluate(
    () =>
      document.documentElement.scrollHeight <= window.innerHeight && document.documentElement.scrollWidth <= window.innerWidth,
  );
  expect(fits, 'the window itself never scrolls').toBe(true);
});

test('all seven Notices rows are reachable inside the modal scroll body at a constrained height', async ({ page }) => {
  await page.setViewportSize({ width: 520, height: 240 });
  await open(page);
  await button(page, 'Settings').click();
  await page.getByRole('dialog', { name: 'Settings' }).getByRole('button', { name: 'Notices', exact: true }).click();
  const body = page.locator('#settings .settings-body');
  const rows = page.locator('#settings .notices li');
  await expect(rows).toHaveCount(7);
  await expectEveryItemReachable(rows, { minItems: 7, container: body, checkAll: true });
  const fits = await page.evaluate(
    () =>
      document.documentElement.scrollHeight <= window.innerHeight && document.documentElement.scrollWidth <= window.innerWidth,
  );
  expect(fits, 'the window itself never scrolls').toBe(true);
});
