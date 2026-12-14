# Settings › Updates (Mac)

The owner approved this at revision 2. `index.html` is the review page. `images/` has `today-desktop-<scheme>.png` (Settings scrolled to the end, with no Updates section) and `proposed-<state>-desktop-<scheme>.png` for each of the 17 states below, in light and dark at desktop width. The reference implementation is the branch `design/settings-updates` (not for landing): `UpdatesSection.svelte`, the `.update-*` rules in `app.css`, and one line in `SettingsPanel.svelte`. Its `?updates=<state>`, `?notes=1` and `?autoUpdates=1` mock knobs exist only for the captures; the build drives the section from the native updater. Everything not named here stays as it is.

## Where it sits

A new section, heading "Updates" (the existing `h3.section`), between Local AI and About, on the Mac only. Scriber Web doesn't render it.

## One fixed layout

Every state has the same rows, in this order, so a state change moves nothing in the section or below it:

1. **Facts:** a `dl.update-facts` grid with three rows, gap 2 px. Each row is a flex row with gap 12 px. The `dt` is in `--muted`, with a minimum width of 96 px. The `dd` uses tabular figures.
   - Installed: "<version> (build <n>)", or just "<version>" on a build without update metadata.
   - Channel: "Stable", "Preview", or "None" when updates aren't set up.
   - Last checked: "Never", or a relative time ("Just now", "2 days ago"). A failed check keeps the last successful time.
2. **Status line:** `p.update-status`, in `--muted` with tabular figures. It always reserves two lines (`min-height: 2lh`), including when it is empty. Errors and blockers use `--error`, with `role="alert"`; otherwise it uses `role="status"`.
3. **Daily check:** the existing switch, labelled "Check for updates automatically every day". It is off by default, and disabled when updates aren't set up.
4. **Action row:** `div.update-actions`, a flex row with gap 8 px. It holds:
   - The action button `button.update-action`. Its minimum width is 190 px, which fits "Check for updates now", so it keeps one width in every state. It uses the primary style when it would install something.
   - The quiet "Release notes" button. Its slot always exists: when there are no notes, it gets `visibility: hidden`, `aria-hidden` and `tabindex="-1"`.

## Release notes

Release notes opens a popover above the action row: absolute, from the row's left edge to its right edge, 4 px above it. It has a maximum height of 160 px and scrolls. It has 8 px × 12 px padding, a 1 px `--line` border, `--radius-card` corners, a `--surface` fill and the `--floating` shadow. The notes are plain text, one list item each. The popover covers what's above it, and nothing moves. With no notes (`releaseNotes` null), the button stays hidden in its slot.

## States

| # | State | Status line | Action button |
|---|---|---|---|
| 1 | Not set up | Updates aren’t set up for this build. | Check for updates now, disabled. Every control is disabled. |
| 2 | Never checked | (empty) | Check for updates now |
| 3 | Checking | Checking for updates… | Checking…, disabled |
| 4 | Up to date | Scriber is up to date. | Check for updates now |
| 5 | Update available | Scriber 0.21.0 (build 31) is available. | Update now (primary) |
| 6 | Release notes open | as 5 | as 5 |
| 7 | Downloading | Downloading Scriber 0.21.0… 18.4 of 43.0 MB (or "… 18.4 MB" when the total is unknown) | Downloading…, disabled |
| 8 | Verifying | Verifying Scriber 0.21.0… | Verifying…, disabled |
| 9 | Ready | Scriber 0.21.0 is ready to install. | Restart and update (primary). Quitting never installs it. |
| 10 | Restarting | as 9 | Restarting…, disabled, until Sparkle takes over |
| 11 | Install blocked | A blocker, in `--error` | Restart and update, to retry |
| 12 | Check failed | Couldn’t check for updates. Try again. | Check for updates now |
| 13 | Private feed unreachable | Couldn’t reach the update server. Allow Scriber in System Settings › Privacy & Security › Local Network. | Check for updates now |
| 14 | Download failed | Couldn’t download the update. Try again. | Update now |
| 15 | Verification failed | Couldn’t verify the update. Try again. | Update now. The package is discarded. |
| 16 | Install failed | Couldn’t install the update. Try again. | Restart and update. The prior app stays installed. |
| 17 | Updated, couldn’t reopen | Scriber updated to 0.21.0, but couldn’t reopen automatically. Quit and open Scriber again, or reinstall it. | Check for updates now. Installed still shows the running version. |

Release notes is available in states 5–11 and 14–16.

Blocker wordings for state 11:

- "Can’t update while a recording is in progress. Try again when it ends."
- "Can’t update while a recording is paused. Finish or discard it, then try again."
- "Can’t update while a transcript is being processed. Try again when it’s done."
- "Can’t update while a speech model is downloading. Try again when it’s done."
- "Can’t update while the library is saving. Try again in a moment." (both the audio encode and the title summary)
- "Can’t update while the speech model is switching. Try again in a moment."
- "Couldn’t finish saving your settings and library. Try again." (when flushing pending writes fails before handoff)

State 13 appears only when an unreachable private feed is the cause.

## No nag

Nothing about updates appears outside Settings: no badge, no banner and no menu-bar item.

## Checks

- Measure the boxes of the facts, the status line, the switch, the action button and the Release notes slot in every state. Each box is identical across states.
- The action button is at least 190 px wide, and its widest label isn't clipped.
- Opening Release notes moves nothing.
- Scriber Web has no Updates section.
