# Settings drop-downs

The owner approved this at revision 1. `index.html` is the review page. `images/` has today and proposed captures (`today-<state>-<device>-<scheme>.png`, `proposed-<state>-<device>-<scheme>.png`) for desktop and iPhone in light and dark, plus `today-mac-today.png`, the owner's screenshot of the bug in the Mac app. The reference implementation is the branch `design/settings-dropdowns` (one commit, not for landing). Its `?manyModels=1` mock knob only lists more models for the screenshots. Everything not named here stays as it is.

## The bug and the fix

In the Mac app (WebKit), `.settings-body` is a flex column whose children can shrink. When the panel overflows, the native `<select>`s are squeezed below their text height and clip descenders. Chromium doesn't reproduce this, so the mock's "today" captures look fine and the Mac screenshot is the evidence.

- `.settings-body > * { flex-shrink: 0; }`: every row keeps its own height.
- The three `<select>`s (`#silence-split`, `#cleanup-model`, `#summary-model`) become one new component, `Dropdown.svelte`. The labels, the options (including "<model> (not installed)"), the disabled rules and the callbacks are unchanged.

## The drop-down (`Dropdown.svelte`)

- **Closed:**
  - A button with `aria-haspopup="listbox"` and `aria-expanded`, named by the existing `<label for>`.
  - Full width, 32 px minimum height (44 px in the mobile block), padding 0 30 px 0 10 px.
  - A 1 px `--line-strong` border, `--radius-control` corners and a `--bg` fill.
  - The value left-aligned with an ellipsis, and a 12 px chevron-down in `--muted`, 10 px from the right.
  - Open, the border is `--accent-ink`. Disabled uses the shared 0.45 opacity.
- **Open:**
  - A fixed popover as wide as the field, 4 px below it, or above when there's under 180 px below and more above. Its max height is 280 px, or the room available.
  - The microphone menu's look: `--surface`, a 1 px `--line` border, `--radius-card` corners, the `--floating` shadow and 4 px padding.
  - A `role="listbox"` of `role="option"` rows with `aria-selected`, using `aria-activedescendant` for the arrowed row.
  - Each row is 30 px high (44 px on mobile), with a 1 em ✓ column in `--accent-ink` beside the selected value. The active row has the `--bg` tint.
- **Keys:** arrow keys, Home, End, Return (choose), Escape (close, focus back to the field), and Tab (close). A click outside closes it.
- **Search:** a list of more than 8 options gets a "Search models" field at the top (32 px, 44 px on mobile), which takes focus and narrows by substring. With nothing left, the list shows "No models match." in `--muted`. The pause list never searches.

## Strings

New: "Search models" (placeholder and accessible name), "No models match.". No other string changes.

## Checks

- In the Mac app with Settings overflowing, each drop-down is at least 32 px tall and no text is clipped.
- Opening a drop-down moves nothing in the panel, and the status row keeps its slot.
- Tests that find the drop-downs with `getByRole('combobox', …)` use the button and the listbox instead.
