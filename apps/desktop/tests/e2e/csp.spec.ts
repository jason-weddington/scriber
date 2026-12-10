import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { extname, join, resolve } from 'node:path';

import { build } from 'vite';

import { expect, test } from './fixtures';

import { button, press } from './helpers';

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
  '.woff2': 'font/woff2',
};

let dist = '';

test.beforeAll(async () => {
  dist = mkdtempSync(join(tmpdir(), 'csp-'));
  await build({ logLevel: 'silent', build: { outDir: dist, emptyOutDir: true } });
});

test.afterAll(() => {
  rmSync(dist, { recursive: true, force: true });
});

test('the built app runs under the production CSP with no violations and decodes all local fonts', async ({ page }) => {
  const conf = JSON.parse(readFileSync(CONF, 'utf8')) as { app: { security: { csp: string } } };
  const csp = conf.app.security.csp;
  const fontRequests: string[] = [];
  await page.route(`${ORIGIN}/**`, async (route) => {
    const path = new URL(route.request().url()).pathname;
    if (path.endsWith('.woff2')) fontRequests.push(path);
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
  await page.goto(`${ORIGIN}/`);
  await expect(page.locator('html')).toHaveAttribute('data-bridge', 'mock');
  await expect(page.getByRole('heading', { level: 1 })).toBeVisible();
  // Through to the transcript, Settings and Notices, so every state and all
  // four self-hosted font faces render under the production CSP.
  await press(page, 'New');
  // The microphone menu's popover is placed with style directives, which the CSP must allow.
  await page.getByRole('button', { name: /^Microphone/ }).click();
  await expect(page.getByRole('menuitemradio').first()).toBeVisible();
  await page.keyboard.press('Escape');
  await press(page, 'Record', 'Pause', 'Resume', 'Done');
  await expect(page.getByRole('textbox', { name: 'Transcript' })).toBeVisible();
  await button(page, 'Settings').click();
  const dialog = page.getByRole('dialog', { name: 'Settings' });
  await expect(dialog).toBeVisible();
  await dialog.getByRole('button', { name: 'Notices', exact: true }).click();
  await expect(dialog.getByRole('heading', { name: 'Notices' })).toBeVisible();
  await expect(dialog.locator('.notices li')).toHaveCount(7);

  const loadedFonts = await page.evaluate(async () => {
    await document.fonts.ready;
    return [...document.fonts]
      .filter((f) => f.status === 'loaded')
      .map((f) => `${f.family.replace(/^['"]|['"]$/g, '')}:${f.weight}`)
      .sort();
  });
  expect(loadedFonts).toEqual([
    'Commit Mono:400',
    'Instrument Sans:400',
    'Instrument Sans:500',
    'Instrument Sans:600',
  ]);
  expect(new Set(fontRequests).size).toBe(4);
  expect(violations).toEqual([]);
});
