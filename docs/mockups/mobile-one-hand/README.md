# Scriber Web on an iPhone, one-handed (approved)

Approved r1 on 2026-12-10 (art_01a261d9-e250-7383-aacc-d9fa89138fab), for roadmap item rmi_01a261d1-52bc-70a8-9718-03b02fdf315b, after v0.20.0. `index.html` is the approved review page. The images are the proposal's captures from the app's mock bridge at iPhone portrait width (393 × 852), named `<state>-iphone-<scheme>.png`.

- **Only at 600 px wide or less.** Mac and iPad layouts are unchanged: their captures are pixel-identical to `main`.
- **A dock at the bottom of the screen** holds every control.
  - Its top row (48 px) has the Library icon on the left, the Settings icon on the right, and Discard between them, in a slot that's reserved even when hidden.
  - Its main row (60 px) holds the phase's one or two big actions, each at least 56 px tall, in 18 px type, with an icon:
    - nothing started: New;
    - ready: Record;
    - recording: Pause and Done;
    - paused: Resume and Done;
    - transcribing: Copy and New, both disabled;
    - transcript: Copy and New;
    - couldn't transcribe: Retry;
    - a library recording: Copy and New;
    - can't reach the server: Connect and Try again.
  - The dock's height never changes.
- **The top band** keeps only the recorded time. New, the keyboard hints and the transcript's copy icon are hidden on a phone.
- **The status line** reserves two lines (48 px). Its wording says "Tap" instead of "Click".
- **Type** is 16 px.
- **The library** covers the recorder above the dock, with rows at least 60 px tall. The dock's Library button shows the toggle on state (accent border and text) while the library is open. Picking a recording closes the library.
- **Settings and Connect** are sheets from the bottom edge.
  - Fields and buttons are at least 44 px tall, and Close is a 44 px target.
  - Connect's button is full width at the bottom.
  - Speech model cards get a 22 px radio, a 16 px name and the facts in two columns. The whole card is clickable.
  - Notices stack each credit, with the licence link beside it.

Reference code is on the branch `design/mobile-one-hand` at ec229a4 (not for landing): `App.svelte` (the dock), `app.css` (the `@media (max-width: 600px)` block), `EngineChoice.svelte`, `Notices.svelte`, `ConnectPanel.svelte`, and `icons.ts` (pause, play and plus). The `?web=1` and `?connect=1` mock knobs exist only on that branch.

## Revision 2 (approved 2026-12-12)

Jason approved revision 2 of this mock on 2026-12-12. `r2.html` is its review page. The `r2-<state>-iphone-<scheme>.png` images show the changed states (ready, recording, finished, entry), and the review page also has today's captures beside them. Everything else above still holds, except these changes:

- **Copy above the transcript.** On a phone, the transcript box's own Copy button shows again, at the right end of the "Transcript" label row above the box (`top: -42px; right: -6px`, 44 × 44). It never covers text and stays in view above the keyboard while the transcript is edited. It copies the edited draft through the existing copy action. The textarea's right padding goes back to 12 px. The automatic copy after transcribing stays.
- **One Copy, not two.** The dock's main row drops Copy. Transcribing, transcript and a library recording all show New alone, full width, as the primary action. CopyButton's `dock` variant then has no caller, so delete it.
- **Rows swapped.** The main row (60 px) comes first, in the DOM and in the dock grid (`grid-template-rows: var(--dock-main) var(--dock-top)`). The Library / Discard / Settings row (48 px) is under it. The dock gains `padding-top: 12px`, so the big buttons don't touch its top border.
- **Raised.** The space under the dock is `--dock-gap: calc(36px + env(safe-area-inset-bottom, 0px))`, three times today's 12 px. The page doesn't set `viewport-fit=cover`, so the inset is 0 today. `--dock-height` is `main + top + 12px + gap`, which keeps `.library` and `main` clear of the dock. The dock's height is the same in every phase.
- Mac and iPad are unchanged.

Reference code is on the branch `design/dock-reach` at c54c1b6 (not for landing): `apps/desktop/src/App.svelte` and `apps/desktop/src/app.css`. `tests/e2e/mobile.spec.ts` asserts the old row order and the dock Copy, so update it.

