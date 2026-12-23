# Changelog
All notable changes to this project will be documented in this file. See [conventional commits](https://www.conventionalcommits.org/) for commit guidelines.

- - -
## v0.24.0 - 2026-12-23
#### Features
- SpeechRuntime::with_detected_language lets the model detect the spoken language - (c08c2d1) - Jason Weddington
#### Documentation
- log what stopped the first release from a new machine - (6cf1cc0) - Jason Weddington, *Claude Opus 5.6*
#### Tests
- Engine tests with two recorded parts wait for the first part's text - (9ff496e) - Jason Weddington, *Claude Opus 5.6*
- Updates tests wait for fonts before measuring the Settings panel - (eabaf42) - Jason Weddington, *Claude Opus 5.6*

- - -

## v0.23.0 - 2026-12-22
#### Features
- SpeechRuntime::with_language sets the spoken language an embedding app transcribes - (bca04d1) - Jason Weddington
- Reset to defaults in Settings puts every setting back in one save - (5911c1c) - Jason Weddington
- A Settings switch turns off the notification shown when a transcript is copied - (ca3b243) - Jason Weddington
- Play a single pop when recording starts in the menu bar app - (968fdc2) - Jason Weddington
- Connect menu bar auto-paste to macOS and the approved Recording settings - (f0c322f) - vortac-dispatch
- Define auto-paste preferences, shortcut finish attribution and the menu bar paste rule - (cc20d81) - vortac-dispatch
#### Bug Fixes
- Pressing the current shortcut while changing it sets it instead of starting a recording - (fab6d11) - Jason Weddington
- The recording-start sound is one pop, not the whole two-pop copy sound - (9327940) - Jason Weddington
- Changing a shortcut in Settings captures the keys you press on the Mac - (1c67949) - Jason Weddington
- Keep top bar draggable while Settings modal is open on desktop - (b3fe4be) - vortac-dispatch
#### Documentation
- (**mockups**) Reset to defaults in Settings (approved r1) - (405b93a) - Jason Weddington, *Claude Opus 5.6*
- (**mockups**) a Settings switch for the copied notification (approved r1) - (90363de) - Jason Weddington, *Claude Opus 5.6*
- start the friction log with the decision that blocked a build - (e187250) - Jason Weddington, *Claude Opus 5.6*
#### Tests
- toggle_hook_runs_once_before_the_accepted_done_state passes every time - (bb343cf) - Jason Weddington
#### Miscellaneous Chores
- Scriber's Rust checks run at most 4 tests at once - (acdbc08) - Jason Weddington

- - -

## v0.22.0 - 2026-12-16
#### Features
- Add persistent streaming VadRuntime and verify_artifact APIs to scriber-engine - (a58e297) - vortac-dispatch
- Restyle Settings modal into two columns and fix speech model card overflow - (b8d7cfb) - vortac-dispatch
#### Documentation
- Settings two-column mock, approved at revision 2 - (22d4bf3) - Jason Weddington, *Claude Opus 5.5*

- - -

## v0.21.0 - 2026-12-15
#### Features
- Implement Mac Settings Updates UI and Playwright journeys - (bbe7471) - vortac-dispatch
- Add macOS Sparkle 2 updater crate, thin src-tauri wiring, and desktop bridge contract - (7e82211) - vortac-dispatch
- Remove hardcoded Ollama default model and disable Local AI when Ollama is unavailable - (c854362) - vortac-dispatch
- Gate Scriber Engine install handoff on idle work and durable saves - (9baeb9d) - vortac-dispatch
- Add dual-channel macOS appcast publisher and offline update tests - (7b6b9c5) - vortac-dispatch
- Add the core Mac updater policy and opt-in Settings contract - (38f0840) - vortac-dispatch
- Bundle pinned Sparkle 2 and upgrade inside-out macOS signing - (bd20801) - vortac-dispatch
- Replace Settings native selects with styled Dropdown component and fix flex-shrink clipping - (2fbd986) - vortac-dispatch
- Support env-driven Developer ID signing, notarization, and archiving in scripts/install.sh - (1a1295d) - vortac-dispatch
- Add deterministic spoken-decimal normalization pass in scriber-core - (deaf362) - vortac-dispatch
- Apply Revision 2 iPhone dock reach and transcript-box Copy layout - (c5ac84c) - vortac-dispatch
- Add scriber-engine cleanup_eval driver for deterministic guard and live Ollama cleanup evals - (4d05d21) - vortac-dispatch
- Expose public catalog_install_state and download_catalog_model APIs in scriber-engine - (7a73151) - vortac-dispatch
- Implement one-handed iPhone mobile layout for Scriber Web - (e45d991) - vortac-dispatch
#### Bug Fixes
- Fix macOS Sparkle 2.10.1 bridge probe deadlock, ABI constants, and phase error routing - (5aba9dd) - vortac-dispatch
- Reject shared-target replacement collisions in cleanup::accept_reply - (62968f8) - vortac-dispatch
- Harden cleanup::filter and accept_reply against vocabulary hijacks - (001e19b) - vortac-dispatch
#### Documentation
- (**design**) approved revision 2 of the one-handed iPhone mock: Copy above the transcript, main row first, dock raised - (c21e461) - Jason Weddington, *Claude Opus 5.5*
- (**mockups**) Settings › Local AI with no default model, greyed when Ollama is unavailable (approved r2) - (d67139a) - Jason Weddington, *Claude Opus 5.5*
- (**mockups**) Settings › Updates on the Mac (approved r2) - (8fa0353) - Jason Weddington, *Claude Opus 5.5*
- (**mockups**) approved Settings drop-downs - (a26cc36) - Jason Weddington, *Claude Opus 5.5*
- (**updates**) document approved Mac Sparkle 2 updater design - (53b1695) - Jason Weddington
#### Tests
- Kill ReleaseGuard drop timeout and LibraryMode::is_on mutant in scriber-engine - (73cf147) - vortac-dispatch
#### Miscellaneous Chores
- Disable debuginfo and incremental builds for cargo-mutants in scripts/gate.sh - (fd90868) - vortac-dispatch

- - -

## v0.20.0 - 2026-12-10
#### Features
- Make the entire speech model card clickable to select an installed model - (b8ac931) - vortac-dispatch
- Format dictated email addresses in AI cleanup - (0ea8f0e) - vortac-dispatch
- Wire multi-engine speech model cards into desktop and web Settings - (1aa7131) - vortac-dispatch
- Update Scriber third-party Notices and native macOS About credits - (0660724) - vortac-dispatch
- Expose speech_models over scriber-server WebSocket - (d0d5153) - vortac-dispatch
- Add model-agnostic eval driver example in scriber-engine - (bf36c81) - vortac-dispatch
- Add embedder-ranked vocabulary API and per-model speech hint capability budgets - (bee1709) - vortac-dispatch
- Persist and report requested and effective speech models across existing Scriber bridges - (a14145c) - vortac-dispatch
- Route typed speech hints and timed or untimed results through dictation - (d1525fa) - vortac-dispatch
- Add the core speech model catalog and target-specific verified downloads - (6903f89) - vortac-dispatch
- Reskin Scriber UI in the Vortac design language with Settings sections and Notices - (f0cfd5b) - vortac-dispatch
#### Bug Fixes
- Use Close button instead of silence-split select for Settings fallback focus - (21f22e7) - vortac-dispatch
- Cache catalog GGUF verification and optimistically select installed speech models in Settings - (9ec312e) - vortac-dispatch
- Open Settings dialog scrolled to top without scroll-on-focus jump - (87198ad) - vortac-dispatch
- Update Scriber maintainer and embedder guidance for the GGUF runtime - (9462cac) - vortac-dispatch
- Cut scriber-engine over to transcribe-cpp 0.6.0 and retire whisper-rs - (2e4c7d3) - vortac-dispatch
- Give each model download exclusive ownership of its temporary file - (82b9fcc) - vortac-dispatch
- Pin the Gate 1 Whisper Q8_0 GGUF catalog artifact - (0e5b2d1) - vortac-dispatch
- Keep Settings dialog height fixed across Settings and Notices views - (6076d32) - vortac-dispatch
- Update serde_json to >=1.0.157 in both workspaces to clear RustSec advisories - (f52d36e) - vortac-dispatch
#### Documentation
- (**design**) approved one-handed iPhone mock for Scriber Web - (b1c9e5b) - Jason Weddington, *Claude Opus 5.5*
- (**design**) Parakeet speed from the full 42-case run - (169487d) - Jason Weddington, *Claude Opus 5.5*
- (**design**) model speeds against the Gate 1 Whisper - (ee8ce4a) - Jason Weddington, *Claude Opus 5.5*
- (**design**) Whisper card follows Gate 1 (Q8_0) - (72233ac) - Jason Weddington, *Claude Opus 5.5*
- (**design**) add embedder-ranked vocabulary and per-model hint budgets to multi-engine spec - (8fa1d4b) - Jason Weddington
- (**design**) align Whisper language count to 99 in multi-engine spec - (f9cc47d) - Jason Weddington
- (**design**) reskin mock follows the approved engine lineup (Qwen3-ASR 1.7B) - (0a2b178) - Jason Weddington, *Claude Opus 5.5*
- (**design**) add approved multi-engine speech recognition design (r4) - (c39fc89) - Jason Weddington
- (**design**) approved Vortac reskin mock for Scriber - (62813e3) - Jason Weddington, *Claude Opus 5.5*
- log spoken-shortcut false positive for "command I" - (cd2711d) - Jason Weddington
#### Tests
- Make native Engine::open catalog download tests backend-agnostic across Metal and CPU hosts - (72ea327) - vortac-dispatch

- - -

## v0.19.0 - 2026-12-05
#### Features
- Extract and clean up core symbol-prefixed tokens from conversation context - (683b27b) - vortac-dispatch
#### Miscellaneous Chores
- Refresh Cargo.lock minimally in selftest-checks.sh and update yanked pin-project-lite - (67f5c15) - vortac-dispatch

- - -

## v0.18.3 - 2026-12-05
#### Bug Fixes
- Drop any trailing phrase over silence or 200 ms boundary bleed regardless of text - (433c2ab) - vortac-dispatch

- - -

## v0.18.2 - 2026-12-03
#### Bug Fixes
- Drop trailing phantom phrases whose only loud audio is 100 ms boundary bleed from preceding speech - (5e4743b) - vortac-dispatch

- - -

## v0.18.1 - 2026-12-03
#### Bug Fixes
- Configure native-tls platform roots in Ollama ureq client and catch job panics in Engine - (423ca3d) - vortac-dispatch
- Fix iPadOS Home Screen top scroll-edge fade and traffic-light overlap in Scriber Web - (c8b5fcb) - vortac-dispatch

- - -

## v0.18.0 - 2026-12-02
#### Features
- Add VocabularyOrder::VocabularyFirst to scriber-core and scriber-engine - (09359e0) - vortac-dispatch
- Add VocabularyOrder::VocabularyFirst and Ollama Cloud cleanup to scriber-core and scriber-engine - (1990a0b) - vortac-dispatch

- - -

## v0.17.0 - 2026-12-01
#### Features
- Add application-managed speech model lifecycle to scriber-core and scriber-engine - (41f9310) - vortac-dispatch
#### Documentation
- document application-managed speech model lifecycle - (cdbb632) - Jason Weddington

- - -

## v0.16.1 - 2026-11-28
#### Bug Fixes
- Add Whisper::with_gpu_device to select a GPU device index on load - (403852e) - vortac-dispatch
#### Documentation
- document Whisper::with_gpu_device and whisper.rs test scope - (7fdb8c0) - Jason Weddington

- - -

## v0.16.0 - 2026-11-28
#### Features
- Expose opt-in vulkan Cargo feature on scriber-engine forwarding whisper-rs/vulkan - (1c230ac) - vortac-dispatch
#### Documentation
- document opt-in scriber-engine vulkan feature - (932a167) - Jason Weddington

- - -

## v0.15.0 - 2026-11-24
#### Features
- Add EngineConfig::library_summaries to let embedders disable library summary jobs - (35a6a54) - vortac-dispatch
#### Bug Fixes
- Guard against silent trailing phantom "Okay."/"OK." and remove "Okay, " from STYLE prompt - (31f2fb8) - vortac-dispatch
#### Documentation
- document EngineConfig::library_summaries and optional Library::summarizer - (a26ee3f) - Jason Weddington
#### Miscellaneous Chores
- (**deps**) update cookie to 0.18.3 for RUSTSEC-2026-0594 - (8b95b76) - Jason Weddington

- - -

## v0.14.0 - 2026-11-22
#### Features
- Bundle SCOWL 60 English dictionary for learning and context jargon filtering - (da52702) - vortac-dispatch
#### Bug Fixes
- (**web**) keep mic capture alive when recording event precedes RPC reply - (6f6e622) - Jason Weddington
- Compute 50 ms waveform levels locally in Scriber Web capture (20 bars/sec) - (e46e858) - vortac-dispatch
#### Documentation
- document bundled SCOWL 60 lexicon for learning and context - (04aaaf1) - Jason Weddington

- - -

## v0.13.0 - 2026-11-22
#### Features
- Web 3: install as an app (manifest, icons), hide the Mac-only settings, the Connect screen and the README - (c870eec) - vortac-dispatch
- Web 2: the web backend for the Svelte app: bridge-web.ts, browser microphone capture, clipboard write and the build:web bundle - (35c4df0) - vortac-dispatch
- Web 1: crates/scriber-server, a WebSocket host around scriber-engine with a shared-token hello, audio frames into StreamRecorder, and static serving - (3c94091) - vortac-dispatch
#### Documentation
- the iPad clipboard check is Jason's after the first deploy, not a build step - (ddcd753) - Jason Weddington, *Claude Sonnet 5.5*
- design for Scriber on the web (scriber-server, WebSocket protocol, PWA client) - (8f86b91) - Jason Weddington, *Claude Sonnet 5.5*
- rename CLAUDE.md to AGENTS.md and state how work lands today (branches, the Vortac factory, releases, install, coverage floors) - (43ff832) - Jason Weddington, *Claude Sonnet 5.5*
- document set_context and set_terms in the README for apps that embed the engine - (d451be2) - Jason Weddington, *Claude Sonnet 5.5*
#### Tests
- (**server**) decouple wire fixture version check from crate version - (ec43e39) - Jason Weddington
- (**web**) eliminate timing races and server keep-alive hang in web e2e - (84bad73) - Jason Weddington
#### Miscellaneous Chores
- (**deps**) update url to 2.5.9 for RUSTSEC-2026-0592 and async-executor - (434e4c0) - Jason Weddington
- (**engine**) replace chrono with jiff and drop RUSTSEC-2026-0543 ignores - (0ef4221) - Jason Weddington

- - -

## v0.12.0 - 2026-11-19
#### Features
- Engine app terms: always-included embedder terms with spoken forms, outside the 30 context cap, in Whisper's prompt and the cleanup glossary - (10a650e) - vortac-dispatch
#### Tests
- check warmer termination without forbidding in-flight release - (4958b54) - Jason Weddington
#### Miscellaneous Chores
- (**deny**) ignore RUSTSEC-2026-0543 (chrono is unmaintained, no safe upgrade) in both workspaces - (983192b) - Jason Weddington, *Claude Sonnet 5.5*

- - -

## v0.11.1 - 2026-11-13
#### Bug Fixes
- retain troubleshooting WAVs without the recording library - (4f128f6) - Jason Weddington

- - -

## v0.11.0 - 2026-11-10
#### Features
- (**70081546**) menu bar: pulse the icon from Done until the transcript is copied, and play a soft Pop when it is (Settings switch, on by default) - (3408654) - Jason Weddington, *Claude Opus 5.5*

- - -

## v0.10.0 - 2026-11-08
#### Features
- (**836dcfe4**) context-aware cleanup for embedding apps: Engine::set_context turns, deterministic jargon extraction, per-recording glossary terms, context.json in the library - (2655875) - Jason Weddington, *Claude Opus 5.5*
#### Miscellaneous Chores
- (**mutants**) floor the mutant test timeout at 60 s so a loaded Mac does not fail releases on a spurious TIMEOUT - (11725f1) - Jason Weddington, *Claude Opus 5.5*

- - -

## v0.9.0 - 2026-11-08
#### Features
- (**a21ee7b1**) menu bar: a second global shortcut, Pause/Resume (default ⌥⌘P), changeable in Settings - (3246666) - Jason Weddington, *Claude Opus 5.5*

- - -

## v0.8.0 - 2026-11-07
#### Features
- (**1886362a**) scriber-engine StreamRecorder: a Recorder adapter fed pushed 16 kHz PCM chunks, reusing the core Tap and feeder, selected through EngineConfig.recorder - (3becde9) - claude-code-sonnet, *Claude Sonnet 5.5*

- - -

## v0.7.0 - 2026-11-07
#### Features
- (**f007202e**) While local-AI post-processing runs, the status says 'Post-processing with local AI…' instead of 'Transcribing…' - (68051b4) - claude-code-sonnet, *Claude Sonnet 5.5*

- - -

## v0.6.1 - 2026-11-05
#### Bug Fixes
- (**933dce41**) Strip leaked trailing JSON braces and quotes from cleanup replies - (816176e) - claude-code-sonnet, *Claude Sonnet 5.5*

- - -

## v0.6.0 - 2026-11-05
#### Features
- (**7736710e**) Structured cleanup replacements and self-learning vocabulary loop - (8a9130f) - claude-code-sonnet, *Claude Sonnet 5.5*
#### Bug Fixes
- wrap the no-speech-was-heard warning on narrow windows - (7860066) - Jason Weddington
#### Tests
- (**cleanup**) cover boundary conditions for mutation testing - (7346191) - Jason Weddington

- - -

## v0.5.0 - 2026-11-04
#### Features
- Menu-bar dictation: a Scriber icon in the macOS menu bar with New/Record, Pause, Done, Discard and Quit, background running, and a global toggle shortcut - (8e54598) - talos-deepseek
- Settings: a custom location for the Whisper model, so several apps can share one download - (5ca81fa) - talos-deepseek
- Settings: the learned-vocabulary file's location is configurable, like the vocabulary file's - (03a9fb3) - talos-deepseek
#### Documentation
- roadmap entry for menu-bar dictation with a global shortcut - (13b17fd) - Jason Weddington, *Claude Opus 5.5*
- README example of dictation built into another app with Scriber's crates - (89a8165) - Jason Weddington, *Claude Opus 5.5*

- - -

## v0.4.0 - 2026-11-03
#### Features
- (**5b98ddd5**) extract example, round 2 for study 104: stage-2 pieces carry their own decode's full phrases, segment timeline offsets, and a repeat-decode determinism check; read afconvert's extensible float WAV - (87037d9) - claude-code-sonnet, *Claude Sonnet 5.5*
- (**73fd283f**) scriber-engine example `extract` for applied-science study 104: decode features, Silero VAD spans and stage-2 transcripts from a recording folder - (6cfc0bf) - claude-code-sonnet, *Claude Sonnet 5.5*
- (**c728650f**) Hidden setting keep_segments: a finished recording also keeps each part's exact WAV in its library folder - (f2ba655) - claude-code-sonnet, *Claude Sonnet 5.5*
#### Bug Fixes
- (**194eca60**) Silence profile skips the first 200 ms of each segment (device startup near-silence) - (582c71c) - claude-code-sonnet, *Claude Sonnet 5.5*
#### Documentation
- README screenshots of the ready, recording and settings screens - (4039cb4) - Jason Weddington, *Claude Opus 5.5*
- build agents mutation-test their own diff before finishing a crates/ change - (27cbb0c) - Jason Weddington, *Claude Opus 5.5*
#### Miscellaneous Chores
- release.sh also pushes main and the new tag to the public github remote - (c1edb46) - Jason Weddington, *Claude Opus 5.5*
- take LICENSE-MIT verbatim from the SPDX license list (only the copyright line filled in) - (0ba5e82) - Jason Weddington, *Claude Opus 5.5*
- license Scriber as MIT OR Apache-2.0, with both license files and a README section - (0577bbe) - Jason Weddington, *Claude Opus 5.5*

- - -

## v0.3.0 - 2026-10-31
#### Features
- (**23229a72**) Optional silence segmentation: close a segment after a sustained pause in speech so text fills in without pressing Pause - (1edb3d6) - claude-code-sonnet, *Claude Sonnet 5.5*
- (**ab44e90d**) Learn vocabulary from the user's corrections: a word fixed in the transcript before Copy is remembered, and its spelling enforced next time - (a5fc795) - claude-code-sonnet, *Claude Sonnet 5.5*
- (**c23e8653**) Snapshot publishes the transcript so far (partial) while recording and Whisper's raw transcript (rawText) when finished; Action::Accept learns from an edited text without a clipboard write - (d02f674) - claude-code-sonnet, *Claude Sonnet 5.5*
#### Bug Fixes
- (**c4be7824**) No layout shift: the Learned notice and every in-state message share one fixed-height status line, guarded by an e2e test - (4846557) - claude-code-sonnet, *Claude Sonnet 5.5*
- Learned-spelling loop always moves forward, and tests pin the learning and silence boundaries that mutation testing found unguarded - (4250470) - Jason Weddington, *Claude Opus 5.5*
- release.sh pushes the new version tag, which --follow-tags skipped because cog's tags are lightweight - (9f3d9d3) - Jason Weddington, *Claude Opus 5.5*

- - -

## v0.2.0 - 2026-10-31
#### Features
- (**062a2dfe**) Rework the record controls so keyboard use is shown cleanly, keeping Space, Space, Return - (32240e6) - claude-code-sonnet, *Claude Sonnet 5.5*
- (**0b4b1915**) Make the live waveform the centrepiece of the recording screen, with its own recording colour - (7a8a4c4) - claude-code-sonnet, *Claude Sonnet 5.5*
- (**11280e3e**) Copy becomes a two-sheets icon inside the transcript box that turns into a green check, and every button gets hover and pressed states - (c29b81e) - Jason Weddington, *Claude Opus 5.5*
- (**26d7703e**) Settings opens as a centred modal that dims the rest of the app - (df62f05) - claude-code-sonnet, *Claude Sonnet 5.5*
- (**5b390665**) Library: summary-first rows grouped by day, and a drawer the user can resize by dragging its edge - (c46cb17) - claude-code-sonnet, *Claude Sonnet 5.5*
- (**5e3ae279**) Move the version into Settings, remove the footer, and show the vocabulary file's name rather than a cut-off path - (bf59625) - claude-code-sonnet, *Claude Sonnet 5.5*
- (**7515230d**) Dictated keyboard shortcuts come out as Mac glyphs (⌘, ⇧⌘P), by a deterministic rule after cleanup - (5ec3ee6) - claude-code-sonnet, *Claude Sonnet 5.5*
- (**a3b87c88**) Show the active microphone, and let the user pick the input device from a right-click menu - (1f71c8f) - claude-code-sonnet, *Claude Sonnet 5.5*
- (**b8eaea99**) Command-comma opens the Settings modal - (f079316) - claude-code-sonnet, *Claude Sonnet 5.5*
#### Bug Fixes
- (**4416492e**) Calm the waveform so normal speech stays inside its band, and give library day groups larger headers with a dividing line - (e9f9084) - claude-code-sonnet, *Claude Sonnet 5.5*
- (**490712b1**) Force the cleanup reply into a JSON schema so the model's commentary cannot reach the transcript - (314beb7) - Jason Weddington, *Claude Opus 5.5*
- (**4ca4d08a**) Cleanup prompt: write clock times with a colon (9:43 a.m., not 9.43 a.m.) - (753a964) - claude-code-sonnet, *Claude Sonnet 5.5*
- (**806d4c03**) Window chrome: remove the Dictation heading, move the drawer toggle left in full screen, space it from the traffic lights, and use a real gear for Settings - (58003f1) - claude-code-sonnet, *Claude Sonnet 5.5*
- (**a94c33ed**) Dragging the drawer's edge no longer selects text in the library or the transcript - (f0ad96b) - claude-code-sonnet, *Claude Sonnet 5.5*
- (**b6936526**) Trailing trim keeps quiet speech (0.002 threshold); drop a phantom last phrase only when its own audio is silent - (72868b5) - claude-code-sonnet, *Claude Sonnet 5.5*
- (**c7874793**) Tighten the UI wave: mic menu pressed state, popover direction tests, settings alert size test, and an honest copied-state axe test - (0658a89) - Jason Weddington, *Claude Opus 5.5*
- (**ea539eb5**) Library: a thin line under every recording, replacing the line above each day header - (5a1de0d) - claude-code-sonnet, *Claude Sonnet 5.5*
- Shortcut matcher always moves forward, and a two-modifier bare letter stays spoken; mutation testing runs six jobs - (948affc) - Jason Weddington, *Claude Opus 5.5*
- Settings labels say what the local AI does: library titles, not summaries - (6cf8eba) - Jason Weddington, *Claude Opus 5.5*
#### Documentation
- tidy the two design corrections - (ce91971) - Jason Weddington, *Claude Opus 5.5*
- correct the drawer's save cadence and the settings dialog's name in the design - (dbbd753) - Jason Weddington, *Claude Opus 5.5*

- - -

## v0.1.0 - 2026-10-29
#### Features
- (**036efceb**) Settings: choose the summary model and the post-processing model from dropdowns of installed Ollama models - (a0074f6) - claude-code-sonnet, *Claude Sonnet 5.5*
- (**6de17c4c**) Cleanup repairs self-corrections into what the speaker meant, with a new-word budget that scales with transcript length - (eff2feb) - claude-code-sonnet, *Claude Sonnet 5.5*
- (**a796c5d7**) Keep the post-processing model loaded in Ollama while Scriber is open - (ee7e9ed) - claude-code-sonnet, *Claude Sonnet 5.5*
- (**c98ac5b6**) Optional local-LLM cleanup pass: fix vocabulary misspellings and spoken self-corrections in the transcript - (7968bda) - claude-code-sonnet, *Claude Sonnet 5.5*
- (**e4de7427**) Vocabulary file setting: a path with a Browse button and an Open in Text Editor button - (3bbb467) - claude-code-sonnet, *Claude Sonnet 5.5*
- list only text-generating Ollama models in the model dropdowns, hiding embedding models - (4e0d222) - Jason Weddington, *Claude Opus 5.5*
- recording library: a left drawer of past dictations titled by date and time, with local-AI summaries and m4a audio - (b083ad9) - Jason Weddington, *Claude Opus 5.5*
- rescale the level meter to real voice levels, with thin red bars sized to the width - (066f6d3) - Jason Weddington, *Claude Opus 5.5*
- extract scriber-engine, a reusable engine crate with the Tauri app as a thin client - (efd5a6c) - Jason Weddington, *Claude Opus 5.5*
- live input-level waveform, keyboard shortcuts, model auto-download and launch warm-up - (e8b0dfb) - Jason Weddington, *Claude Opus 5.5*
- record-light app icon (black, red record dot, thin red ring); SVG source in apps/desktop/icon-source - (c004f68) - Jason Weddington
- dictation with segment-wise local Whisper transcription - (1452be4) - Jason Weddington, *Claude Opus 5.5*
#### Bug Fixes
- (**3b9457e0**) Strip a leaked </think> block from Ollama replies so cleanup and summaries are not rejected - (b0aa09d) - claude-code-sonnet, *Claude Sonnet 5.5*
- (**bce60264**) Trim trailing silence from each segment before transcribing, so Whisper stops appending a phantom "Thank you." - (e56f028) - Jason Weddington, *Claude Opus 5.5*
- (**build**) set macOS 13.0 minimum so whisper.cpp compiles in the release build (Tauri's 10.13 default lacks std::filesystem) - (a85d06f) - Jason Weddington
- drop segment text with no letter or digit, so a noise-only pause adds no lone period - (3d2c3a0) - Jason Weddington, *Claude Opus 5.5*
- always prime Whisper with a punctuated style sentence so dictations come back punctuated - (a2eded5) - Jason Weddington, *Claude Opus 5.5*
- free the Whisper Metal context before exit so quitting no longer crashes - (7d5d70f) - Jason Weddington, *Claude Opus 5.5*
- bump tokio past yanked 1.54.0 and isolate the docs-only selftest from hook git env - (1734ca2) - Jason Weddington
#### Documentation
- add a roadmap with the claude -p cleanup backend under Later - (410f781) - Jason Weddington, *Claude Opus 5.5*
#### Miscellaneous Chores
- (**build**) require macOS 26 (Tahoe); Scriber targets current Apple Silicon Macs only - (b116743) - Jason Weddington
- run mutation testing only at release, not in the commit, push or full gates - (13393fd) - Jason Weddington, *Claude Opus 5.5*
- scaffold from tinderbox 0.1.0 - (cb1a835) - Jason Weddington

- - -

Changelog generated by [cocogitto](https://github.com/cocogitto/cocogitto).