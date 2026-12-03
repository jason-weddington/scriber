import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { extname, join, resolve } from 'node:path';

import { build } from 'vite';

import type { Page } from '@playwright/test';

import { expect, test } from './fixtures';

import { press } from './helpers';

// The built app (what Tauri serves) under the exact production CSP from
// tauri.conf.json, on the browser mock: any inline script or style, eval or
// stray origin in the bundle shows up here as a violation instead of as a
// blank window in the packaged app.

const CONF = resolve(process.cwd(), 'src-tauri/tauri.conf.json');
const ORIGIN = 'http://csp.test';
const TYPES: Record<string, string> = {
  '.html': 'text/html',
  '.js': 'text/javascript',
  '.css': 'text/css',
  '.svg': 'image/svg+xml',
};

let dist = '';

test.beforeAll(async () => {
  dist = mkdtempSync(join(tmpdir(), 'csp-'));
  await build({ logLevel: 'silent', build: { outDir: dist, emptyOutDir: true } });
});

test.afterAll(() => {
  rmSync(dist, { recursive: true, force: true });
});

/** Serves the built app under the production CSP; answers every violation reported, as console text. */
async function underCsp(page: Page): Promise<string[]> {
  const conf = JSON.parse(readFileSync(CONF, 'utf8')) as { app: { security: { csp: string } } };
  const csp = conf.app.security.csp;
  await page.route(`${ORIGIN}/**`, async (route) => {
    const path = new URL(route.request().url()).pathname;
    const file = join(dist, path === '/' ? 'index.html' : path);
    await route.fulfill({
      body: readFileSync(file),
      contentType: TYPES[extname(file)] ?? 'application/octet-stream',
      headers: { 'Content-Security-Policy': csp },
    });
  });
  const violations: string[] = [];
  page.on('console', (m) => {
    if (m.type() === 'error' && /Content Security Policy/i.test(m.text())) violations.push(m.text());
  });
  await page.addInitScript(() => {
    document.addEventListener('securitypolicyviolation', (e) => {
      console.error(`Content Security Policy violation: ${e.violatedDirective} ${e.blockedURI}`);
    });
  });
  return violations;
}

test('the built app runs under the production CSP with no violations', async ({ page }) => {
  const violations = await underCsp(page);
  await page.goto(`${ORIGIN}/`);
  await expect(page.locator('html')).toHaveAttribute('data-bridge', 'mock');
  await expect(page.getByRole('heading', { level: 1 })).toBeVisible();
  // Through to the transcript, so every state's markup renders under the CSP.
  await press(page, 'New');
  // The microphone menu's popover is placed with style directives, which the CSP must allow.
  await page.getByRole('button', { name: /^Microphone/ }).click();
  await expect(page.getByRole('menuitemradio').first()).toBeVisible();
  await page.keyboard.press('Escape');
  await press(page, 'Record', 'Pause', 'Resume', 'Done');
  await expect(page.getByRole('textbox', { name: 'Transcript' })).toBeVisible();
  expect(violations).toEqual([]);
});

test('the production CSP plays media from the asset protocol only', async ({ page }) => {
  // The mock's audio is a data: URL, which media-src refuses: the player's
  // markup raises nothing else, and the refusal reads as a failed playback.
  const violations = await underCsp(page);
  await page.goto(`${ORIGIN}/?library=1`);
  await expect(page.locator('html')).toHaveAttribute('data-bridge', 'mock');
  await page.locator('#library li').first().getByRole('button').first().click();
  await expect(page.getByRole('main').getByRole('alert')).toHaveText("Could not play this recording's audio.");
  await expect(page.getByRole('button', { name: 'Play recording' })).toBeDisabled();
  expect(violations.length).toBeGreaterThan(0);
  for (const v of violations) expect(v).toMatch(/media-src/);
  expect(violations.some((v) => v.includes('data:'))).toBe(true);
});
