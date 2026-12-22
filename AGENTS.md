# Scriber

macOS dictation app: Rust core, Tauri 2 shell, Svelte 5 frontend. New, Record, Pause, Resume, Done; local GGUF speech transcription via `transcribe-cpp`; the transcript lands on the clipboard. `docs/design.md` is the spec and the bridge contract (command names, argument names, JSON shapes, events). Read it before changing behaviour, and change it in the same commit when reality disagrees.

## Layout

- `crates/scriber-core` (root cargo workspace): all logic. No Tauri, no async runtime, no direct I/O: every effect is a trait in `src/ports.rs`. Fakes for every port are in `tests/common`. Owns the pinned Q8_0 GGUF speech model catalog (`speech.rs`), capability-budgeted hints, and shared-folder safe downloads (`download.rs` via `Files::reserve_partial` + atomic rename). The recording library (`library.rs`, `settings.rs`) adds the `Clock`, `Encoder` and `Summarizer` ports, which travel together in `ports::Library` and are only used with the library on.
- `crates/scriber-engine` (root cargo workspace): the core plus the real adapters (cpal, `transcribe-cpp` `=0.6.0` `SpeechRuntime` + Silero VAD `vad_spans` over ggml, `std::fs`, ureq, jiff, afconvert, Ollama over ureq) and a std-thread job queue, behind a small `Engine` API that any Rust app can depend on. No Tauri, no async runtime, no `axum`. Enables `transcribe-cpp`'s `metal` feature on macOS; on Linux builds CPU-only by default and exposes an opt-in `vulkan` Cargo feature (`transcribe-cpp/vulkan`). Model-free runtime logic in `src/speech_runtime.rs` stays in coverage and mutation scope, while only `src/device.rs` and `src/speech_runtime/native.rs` are excluded. Its fakes are in its own `tests/common`. The gate never needs Ollama, afconvert, or speech models: the Ollama adapter is tested against an in-process HTTP stub and the afconvert adapter against stub scripts; the lead checks the real ones on the Mac.
- `crates/scriber-server` (root cargo workspace): axum HTTP/WebSocket host around `scriber-engine` (`StreamRecorder`, `clipboard: None`, `library: true`) with shared-token `/ws`, `GET /healthz` and symlink-safe static serving from `SCRIBER_WEB_DIR`. The only crate allowed to depend on `tokio` and `axum`. Held to the same 100% Rust line coverage floor and zero-survivor mutation scope (`src/**/*.rs`, excluding `src/tests*`), tested in process over loopback WebSockets and a loopback HTTP `/api/tags` stub using `Engine::with_adapters` and local fakes (`src/tests/fakes.rs`).
- `apps/desktop/src-tauri`: its OWN cargo workspace (`apps/desktop/Cargo.toml`, own `Cargo.lock`). A thin client over the engine: the clipboard adapter, the two events and one `#[tauri::command]` per contract entry, each forwarding to the `Engine`.
- `apps/desktop/src`: Svelte 5 + TypeScript. `src/lib/bridge.ts` is the only file that imports `@tauri-apps/*`; outside Tauri it answers from `src/lib/mock.ts`.
- `apps/desktop/tests/unit` (pure TS) and `tests/e2e` (the app in Chromium against the mock), both Playwright.

## Commands

```sh
bash scripts/gate.sh pre-commit      # what every commit must pass (~10 s warm)
bash scripts/gate.sh full            # everything but mutation testing: coverage, audits, e2e, build
bash scripts/gate.sh release         # full plus mutation testing over the core, engine and server; release.sh runs it
cargo nextest run --workspace        # core, engine and server tests while iterating
cd apps/desktop && pnpm test         # frontend unit + e2e while iterating
cd apps/desktop && pnpm dev          # the frontend in a browser, on the mock
bash scripts/install.sh              # zero-config ad-hoc release build, verify signature, install to /Applications
bash scripts/install.sh --build-only --notarize --archive /path/to/Scriber.zip   # Developer ID sign, notarize, staple and archive without installing (override signing file with SCRIBER_SIGN_ENV=/path/to/signing.env; see docs/tauri-design-notes.md)
bash scripts/fetch-model.sh          # download the pinned Whisper Q8_0 GGUF model into the app data folder (never in the gate)
bash scripts/smoke.sh                # real-model check: `say` + ffmpeg + the engine's SpeechRuntime adapter
bash scripts/exit-check.sh [--control]   # Mac exit check: quitting with the model loaded must not abort
cargo run --release -p scriber-engine --example eval -- --dataset <manifest.json> --model <path> --out <dir>   # model-agnostic ASR eval driver (real model; not in the gate)
cargo run --release -p scriber-engine --example cleanup_eval -- --dataset <manifest.json> --mode guards --out <dir> --variant <name>   # deterministic cleanup guard replay eval (offline; not in the gate)
cargo run --release -p scriber-engine --example cleanup_eval -- --dataset <manifest.json> --mode live --model <model> --out <dir> --variant <name>   # live local/cloud Ollama cleanup eval (not in the gate)
cargo run --release -p scriber-engine --example extract -- <config.json>   # study-104 extraction: features, Silero spans, stage-2 transcripts (Mac, real model; not in the gate)
./release.sh                         # gate.sh release (full + mutants), then cog bump --auto, tag, push
```

## Rules

- **`scripts/gate.sh` is the definition of done.** The hooks call it, and so should you before you say anything is finished. Run `bash scripts/gate.sh full` for a change of any size.
- **Hooks check, never fix.** When `fmt` or `cargo-sort` fails, run `cargo fmt --all` or `cargo sort --workspace --grouped` yourself (in both workspaces) and commit again. Never commit with `--no-verify`.
- **Coverage floors only go up.** They are literals at the top of `scripts/gate.sh` (Rust lines, currently 100; frontend lines, currently 99). When coverage climbs, raise them; never lower one to get a change through.
- **Zero surviving mutants** in the core, engine and server production source, checked by `gate.sh release`, which release.sh runs; a survivor found there blocks the release and gets a test.
- **Mutation-test your own diff before you finish** any change to `crates/` (including newly added files: stage them with `git add` or diff a commit against `origin/main`): `git diff origin/main > /tmp/my.diff && mkdir -p target/mutants-tmp && TMPDIR="$PWD/target/mutants-tmp" CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 NEXTEST_TEST_THREADS=1 cargo mutants --in-diff /tmp/my.diff --jobs 4`, then add tests until nothing is missed or times out (a loop must provably advance, so a mutated match cannot hang it). It is not a hook and not part of `gate.sh`; it exists so survivors are fixed where the context is, instead of failing the release.
- **No `#[allow(...)]`.** Use `#[expect(lint, reason = "...")]`, which fails once it is no longer needed.
- **No logic in `src-tauri`**, and no `@tauri-apps` import outside `bridge.ts`. `scripts/check-architecture.sh` enforces both.
- **The mock answers like the core.** When a core rule or JSON shape changes, change `mock.ts`, `tests/unit/mock.spec.ts` and `crates/scriber-core/tests/fixtures/bridge-shapes.json` with it.
- **No layout shift within a screen state.** A message that appears never moves other content: it goes in the one-line status row (`.status-row`) or a space already reserved for it, and `expectNoShift` in `tests/e2e/helpers.ts` guards it.
- **Never launch the GUI app from an agent session**: no `pnpm tauri dev`, no `open` on the bundle, no osascript, no screen capture. macOS attributes the app's permission prompts to whatever launched it. Build and install with `scripts/install.sh`, and let the human open it. Browser tests through Playwright against the mock are fine.
- Every list that can grow scrolls, and gets an `expectEveryItemReachable` test (`tests/e2e/helpers.ts`). Every screen state gets an axe check (`tests/e2e/a11y.spec.ts`).

## How work lands

- **Branches and commits.** Never commit to `main` directly, except a commit that touches only docs (`docs/**` and top-level `*.md`): that goes straight to `main`, and the gate detects it and skips its heavy steps (any non-docs file turns them back on). Everything else is a branch (`feat/…`, `fix/…`, `chore/…`, `docs/…`) squash-merged into `main` with a conventional-commit subject (`type(scope): subject`); the `commit-msg` hook runs `cog verify` and rejects anything else. The type drives the changelog and the version bump, so a change someone using the app could notice is `feat` or `fix`, never `chore`.
- **Through the Vortac factory.** Work is a task on the Vortac board (project scriber). A builder runs on its own branch against `bash scripts/gate.sh full` (the project's gate command), submits, and the rollout's reviewer lands it on `main`. Builders never commit a version bump, tag or release. A builder in a fresh workspace should fetch main with an explicit refspec (`git fetch origin main:refs/remotes/origin/main`) before rebasing, because a plain fetch can leave `origin/main` stale.
- **By hand.** Branch, run `bash scripts/gate.sh full`, `git merge --squash`, commit, `git push origin main`, delete the branch locally and on origin. Push to the public github remote only through `./release.sh`.
- **Releases.** `./release.sh` (maintainer only, from a clean `main` that is not behind `origin/main`) runs `bash scripts/gate.sh release`, which is the full gate plus mutation testing over the whole core, engine and server production source (a few hours, zero survivors allowed), then `cog bump --auto` (SemVer from the conventional commits; it sets the version in the four manifests and both lockfiles and writes `CHANGELOG.md`), tags `vX.Y.Z`, and pushes `main` and the tag to origin and then to github. If it fails at the push, the gate and bump are already done: push the existing commit and tag by hand rather than rerunning it. A dependency advisory that fails `cargo deny` is handled with a reasoned `ignore` entry in `deny.toml` (and `apps/desktop/deny.toml`), dropped when the dependency is replaced.
- **Install and deploy.** For the Mac desktop app, `bash scripts/install.sh` defaults to a zero-config ad-hoc release build, verifies the signature and installs `/Applications/Scriber.app`; it refuses to run while the app is open (the process is `scriber-app`). Pass `--build-only` to skip the running-app check and `/Applications` install, `--notarize` to submit, staple and assess via Apple's notary service, and `--archive <zip>` to publish a round-trip-verified ZIP; set `SCRIBER_SIGN_*` / `SCRIBER_NOTARY_*` or point `SCRIBER_SIGN_ENV` at a plain `KEY=VALUE` file (defaulting to `~/.config/scriber/signing.env` when present) for Developer ID signing (see the Verification section of `docs/tauri-design-notes.md` for flags, precedence and prerequisites). Never launch the app from an agent session; the human opens it. The optional web host (`crates/scriber-server`) runs locally via `cargo run -p scriber-server` (see `README.md` and `docs/design-web.md`); lab deployment config lives outside this repository.
- **Mutation-test your own diff** before you finish any change under `crates/` (the command is in Rules above); a survivor found at release time blocks the release.

## Adding to a feature

Write the rule in `crates/scriber-core/src` with any new effect as a port in `ports.rs` and its fake in `tests/common`, and its real adapter in `crates/scriber-engine/src` (unless it needs Tauri); pin new JSON shapes in `model.rs`, `tests/serde_shapes.rs` and the fixture; keep `src-tauri/src/lib.rs` to the clipboard adapter and one command per contract entry over the `Engine` (it has a 520-line limit, so prefer extending `dictation_act`'s `Action` over a new command), and give the engine a method or `EngineConfig` field when another app would need it too; add the bridge function in `bridge.ts` and its mock in `mock.ts`; update `tests/e2e/contract.spec.ts`'s `CALLS`; and update `docs/design.md` in the same commit. The `transcribe-cpp` / ggml build needs `cmake` (`brew install cmake`) and a C++17 toolchain; enabling the opt-in `vulkan` feature on Linux also needs Vulkan development headers, `glslc`, and `SPIRV-Headers` CMake config.

More: `docs/roadmap.md` (what is planned but not built), `docs/quality-gates.md` (what each gate catches and why), `docs/tauri-design-notes.md` (patterns for Tauri 2 apps on macOS).
