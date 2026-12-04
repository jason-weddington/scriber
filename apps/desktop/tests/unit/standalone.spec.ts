import { expect, test } from '@playwright/test';

import { isIPad, isStandalone } from '../../src/lib/standalone';

test.describe('isStandalone', () => {
  test('accepts display-mode: standalone or navigator.standalone === true', () => {
    expect(isStandalone(true)).toBe(true);
    expect(isStandalone(true, undefined)).toBe(true);
    expect(isStandalone(true, false)).toBe(true);
    expect(isStandalone(true, true)).toBe(true);
    expect(isStandalone(false, true)).toBe(true);
  });

  test('rejects false, absent, and non-boolean truthy standalone inputs', () => {
    expect(isStandalone(false)).toBe(false);
    expect(isStandalone(false, undefined)).toBe(false);
    expect(isStandalone(false, false)).toBe(false);
    expect(isStandalone(false, null)).toBe(false);
    expect(isStandalone(false, 'true')).toBe(false);
    expect(isStandalone(false, 1)).toBe(false);
    expect(isStandalone(false, {})).toBe(false);
  });
});

test.describe('isIPad', () => {
  test('accepts a case-insensitive standalone iPad UA token', () => {
    expect(
      isIPad('Mozilla/5.0 (iPad; CPU OS 17_5 like Mac OS X) AppleWebKit/605.1.15', 'iPad', 5),
    ).toBe(true);
    expect(isIPad('Mozilla/5.0 (ipad; CPU OS 17_5 like Mac OS X)', 'Linux', 0)).toBe(true);
    expect(isIPad('CustomClient IPAD/26.0', '', 0)).toBe(true);
  });

  test('accepts desktop-class MacIntel only when maxTouchPoints > 1', () => {
    const desktopSafariUa =
      'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Safari/605.1.15';
    expect(isIPad(desktopSafariUa, 'MacIntel', 5)).toBe(true);
    expect(isIPad(desktopSafariUa, 'MacIntel', 2)).toBe(true);
    expect(isIPad(desktopSafariUa, 'MacIntel', 1)).toBe(false);
    expect(isIPad(desktopSafariUa, 'MacIntel', 0)).toBe(false);
  });

  test('rejects iPhone, desktop browsers, non-MacIntel touch devices, and UA substrings', () => {
    expect(
      isIPad('Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15', 'iPhone', 5),
    ).toBe(false);
    expect(
      isIPad('Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/130.0.0.0', 'Win32', 10),
    ).toBe(false);
    expect(
      isIPad('Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 Chrome/130.0.0.0', 'Linux x86_64', 10),
    ).toBe(false);
    expect(isIPad('Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)', 'macintel', 5)).toBe(false);
    expect(isIPad('MyiPadApp/1.0', 'MacIntel', 0)).toBe(false);
    expect(isIPad('iPadMini/1.0', 'MacIntel', 1)).toBe(false);
    expect(isIPad('MiniPad/1.0', 'Linux', 5)).toBe(false);
  });
});
