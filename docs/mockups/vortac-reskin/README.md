# Scriber in the Vortac design language (approved)

Approved on 2026-12-09. `index.html` is the approved review page, comparing today with the proposal for every main-window state in light and dark, plus the new settings, a model download and the notices. The images are the proposal's captures from the app's mock bridge in its default 760 × 560 window.

Reference code is on the branch `design/vortac-reskin`, which is not for landing:

- `apps/desktop/src/app.css`: the Vortac tokens. Paper is used when the system is light and Carbon when it is dark, with Instrument Sans and Commit Mono, 3–4 px corners, the control border, and the library on the panel colour.
- `apps/desktop/src/lib/Icon.svelte` and `apps/desktop/src/lib/icons.ts`: the Font Awesome 7 Free Solid icons that replace the hand-drawn ones.
- `apps/desktop/src/lib/EngineChoice.svelte`: the speech model cards (Parakeet TDT 0.6B v3, Qwen3-ASR 1.7B, Whisper large-v3-turbo). Each card has one line and the same facts in aligned columns, and a model downloads inside its own card.
- `apps/desktop/src/lib/Notices.svelte`, opened from Settings › About, carries the CC BY 4.0 credit for NVIDIA Parakeet and the Apache 2.0 credit for Qwen3-ASR.
- `apps/desktop/src/lib/SettingsPanel.svelte`: the sections are Speech model, Vocabulary, Recording, Local AI and About.
- `apps/desktop/src/assets/fonts/`: the two typefaces with their OFL texts.

The model list, sizes, downloads and selection come from the scriber crates, as set out in the multi-engine speech design. The mock holds them in the component.

Refreshed after the approved multi-engine design (docs/design-multi-engine.md, r4): Qwen3-ASR 1.7B replaces Canary-Qwen 2.5B in the settings captures, the notices and the reference branch (f09385f). After Gate 1 the Whisper card shows the Q8_0 file: 0.9 GB, 1.0 GB memory (0803e05). Speeds are restated against that Whisper on one Apple silicon machine: Parakeet 2.5×, Qwen3-ASR 0.6×, from the full 42-case run (latest reference commit on the branch).
