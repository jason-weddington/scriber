// Pure launch-mode and iPad detection helpers for Scriber Web's Home Screen
// chrome adjustments (docs/design-web.md).

/**
 * Whether the page launched as a standalone Home Screen web app: either the
 * `(display-mode: standalone)` media query matches or Safari's non-standard
 * `navigator.standalone` flag is strictly `true`.
 */
export function isStandalone(displayModeStandalone: boolean, navigatorStandalone?: unknown): boolean {
  return displayModeStandalone || navigatorStandalone === true;
}

/**
 * Whether the host is an iPad: either the user agent contains the standalone
 * word `iPad` (case-insensitive) or desktop-class iPadOS Safari reports
 * `platform === 'MacIntel'` with multi-touch (`maxTouchPoints > 1`).
 */
export function isIPad(userAgent: string, platform: string, maxTouchPoints: number): boolean {
  return /\biPad\b/i.test(userAgent) || (platform === 'MacIntel' && maxTouchPoints > 1);
}
