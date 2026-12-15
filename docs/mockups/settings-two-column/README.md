# Settings: two columns, and speech model cards that fit

The owner approved this at revision 2. `index.html` is the review page.

`images/` has `<today|proposed>-<state>-<device>-<scheme>.png`. The devices are:
- `wide`: 1440 × 900
- `default`: 760 × 560
- `narrow`: 520 × 560, the sheet layout
- `ipad`: 1024 × 768
- `iphone`

The states are:
- `top`: Settings as it opens.
- `bottom`: scrolled to the end.
- `down`: Ollama down.
- `dl`: a speech model downloading.
- `notices`: the Notices view.
- `web`: web mode.

The reference implementation is the branch `design/settings-two-column`, which is not for landing. It changes `app.css`, `SettingsPanel.svelte` and `EngineChoice.svelte`. Its `?settingsWeb=1` knob in `App.svelte` exists only for the captures. Everything not named here stays as it is.

## The modal

- **Width:** `#settings` is `width: min(960px, calc(100vw - 32px)); height: auto`, and its max-height is unchanged. `.settings` and `#connect` stay at 520 px.
- **Phone:** inside `@media (max-width: 600px)`, `#settings` gets `width: 100vw`, so the bottom sheet stays full width.

## Two columns

- **Container:** `#settings .settings-body` is a size container (`container-type: inline-size`).
- **Markup:** the body holds `.settings-cols`, which holds two `.settings-col` wrappers. Each is a flex column with an 8 px gap and `min-width: 0`, and its children don't shrink.
  - Left: Speech model (the cards and Speech model folder) and Vocabulary.
  - Right: Recording, Local AI, Server (web mode), `.status-row`, Updates and About.
  - The order is the same as today.
- **Two-column layout:** at `@container (min-width: 840px)`, `.settings-cols` becomes `display: grid; grid-template-columns: minmax(0, 3fr) minmax(0, 2fr); column-gap: 24px; align-items: start`. The right column is then at least 326 px, so `.update-actions` (a 190 px button plus Release notes) fits without wrapping.
  - Each column's first `h3.section` has no top margin, so the two columns start level.
- **Below 840 px:** one column. That includes the default 760 × 560 window.
- **Reserved space in two-column mode:**
  - `#settings .update-status` gets `min-height: 3lh`, so the longest message (the relaunch error) fits in three lines.
  - `#settings .settings-cols .status-row` (including `.wrap`) is fixed at 40 px with `align-items: flex-start`. Its `p` wraps with a two-line clamp, so "Local AI needs Ollama. Install or start Ollama, then reopen Settings." reads in full.
  - The `#settings` prefix is needed so these rules outrank the base rules that come later in the file.

## Speech model cards (`EngineChoice.svelte`)

- **`.facts`:** `font: 11px var(--mono)` with `grid-template-columns: 17ch 13ch 15ch 12ch auto`, each column sized for its longest value in the values' own face. `dt` gets back the sans stack (`'Instrument Sans', -apple-system, BlinkMacSystemFont, sans-serif`) at 11 px.
- **Narrow cards:** `@container (max-width: 529px)` replaces the old 455 px rule. `.facts` becomes `repeat(3, minmax(0, 1fr))` with a `4px 12px` gap (two rows), and `.engine` gets `column-gap: 8px`.
- **Overflow guard:** `.facts dd` adds `overflow: hidden; text-overflow: ellipsis`, so a value can never leave its card.
- **Phone:** the 600 px rule is unchanged.

## Strings

None new.

## Checks

- **Card overflow:** at window widths 760, 900, 1024 and 1440, with and without a visible scrollbar, no descendant of an `.engine` card extends past the card's right edge.
- **No shift at 960 × 640, 1024 × 768 and 1440 × 900:** with the relaunch error in `.update-status` and the Ollama note in `.status-row`, `.update-status` is 60 px, `.status-row` is 40 px, and `.update-actions` and `.about` keep their positions (`expectNoShift`). The existing 17-state Updates no-shift spec still passes.
- **Single column:** at 760 × 560, Settings is one column and the cards show five facts on one line.
- **Phone:** on iPhone, Settings is the full-width bottom sheet.
