import { expect, type Locator, type Page } from '@playwright/test';

/** Loads the app against the mock with these URL parameters (see src/lib/mock.ts). */
export async function open(page: Page, params: Record<string, string> = {}): Promise<void> {
  await page.goto(`/?${new URLSearchParams(params).toString()}`);
  await expect(page.locator('html')).toHaveAttribute('data-bridge', 'mock');
  await expect(page.getByRole('heading', { level: 1 })).toBeVisible();
}

/** The button with exactly this name. */
export function button(page: Page, name: string): Locator {
  return page.getByRole('button', { name, exact: true });
}

/** Clicks each button in turn, waiting for it to be enabled first. */
export async function press(page: Page, ...names: string[]): Promise<void> {
  for (const name of names) {
    await expect(button(page, name)).toBeEnabled();
    await button(page, name).click();
  }
}

/** The status line. */
export function status(page: Page): Locator {
  return page.locator('.status');
}

/** Makes the mock's `name` ('dictation_act', 'dictation_state', 'transcribe') wait until `release`. */
export async function hold(page: Page, name: string): Promise<void> {
  await page.evaluate((n) => {
    window.__mockBridge?.hold(n);
  }, name);
}

export async function release(page: Page, name: string): Promise<void> {
  await page.evaluate((n) => {
    window.__mockBridge?.release(n);
  }, name);
}

/** Every text the mock clipboard was given. */
export async function copied(page: Page): Promise<string[]> {
  return page.evaluate(() => [...(window.__mockBridge?.copied ?? [])]);
}

/**
 * Every item of a list that overflows its container can be scrolled into view,
 * and none is squeezed below its content height (docs/tauri-design-notes.md,
 * "Layout that survives real data"). Use it on every list.
 */
export async function expectEveryItemReachable(
  items: Locator,
  options?: { minItems?: number; container?: Locator; checkAll?: boolean },
): Promise<void> {
  const n = await items.count();
  const minItems = options?.minItems ?? 11;
  expect(n, 'the fixture must overflow the container').toBeGreaterThanOrEqual(minItems);
  if (options?.container !== undefined) {
    const overflows = await options.container.evaluate((el) => el.scrollHeight > el.clientHeight);
    expect(overflows, 'the container must overflow to test scrolling').toBe(true);
  }
  const indices = options?.checkAll ? Array.from({ length: n }, (_, i) => i) : [0, n - 1];
  for (const i of indices) {
    const item = items.nth(i);
    await item.scrollIntoViewIfNeeded();
    // 0.9, not 1: sub-pixel heights leave a fully scrolled item a fraction short.
    await expect(item).toBeInViewport({ ratio: 0.9 });
  }
  const squeezed = await items.evaluateAll((els) => els.filter((e) => e.scrollHeight > e.clientHeight + 1).length);
  expect(squeezed, 'items squeezed below their content height').toBe(0);
}

/** Waits one animation frame: the native `close` event reaches the app about a frame after `dialog.close()`. */
export async function nextFrame(page: Page): Promise<void> {
  await page.evaluate(() => new Promise((r) => { requestAnimationFrame(r); }));
}

/** The box must not move or resize across the action (AGENTS.md: no layout shift within a screen state). */
export async function expectNoShift(page: Page, locator: Locator, action: () => Promise<void>): Promise<void> {
  const before = await locator.boundingBox();
  expect(before).not.toBeNull();
  await action();
  await nextFrame(page);
  const after = await locator.boundingBox();
  expect(after).toEqual(before);
}

/** The two boxes must be equal (AGENTS.md: no layout shift within a screen state). */
export async function expectSameBox(a: Locator, b: Locator): Promise<void> {
  const [boxA, boxB] = [await a.boundingBox(), await b.boundingBox()];
  expect(boxA).not.toBeNull();
  expect(boxB).not.toBeNull();
  expect(boxA).toEqual(boxB);
}
