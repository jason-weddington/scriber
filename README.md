# Scriber

A macOS dictation app built with Rust, Tauri 2 and Svelte 5. Click New, Record, talk, Pause, think, Resume, talk more, then Done: the transcript appears in the window and is already on the clipboard. Transcription is local through `transcribe-cpp` (Q8_0 GGUF models on ggml: Metal GPU on macOS, or CPU / opt-in Vulkan GPU on Linux); nothing leaves the machine. Every finished dictation is kept in a library, a drawer on the left of the window, titled by when it started, with a short title written by a local model and its audio as M4A. `docs/design.md` has the details.

## Screenshots

![Scriber ready to record](images/scriber-main-window.png)

Ready to record: the active microphone shows under the prompt, and Space starts recording.

![Scriber recording](images/scriber-recording.png)

Recording: the live waveform and the red timer show the microphone is on. Space pauses, Return finishes.

![Scriber settings](images/scriber-settings.png)

Settings: the vocabulary file, automatic splitting at pauses, and the optional local-AI (Ollama) cleanup and library titles, each with its own model.

![Dictation built into another app's message box](images/in-use.png)

Here's an example of what you can build with Scriber's crates: dictation inside another app's message box, with its own level meter and timer.

## Prerequisites

macOS with the Xcode command line tools (`xcode-select --install`), then:

```sh
# Rust (the exact toolchain is pinned in rust-toolchain.toml and installs itself)
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh

# Node and pnpm (the pnpm version is pinned in apps/desktop/package.json)
brew install node pnpm

# Git hooks, commit messages, spelling, secrets
brew install lefthook cocogitto typos-cli gitleaks

# transcribe-cpp (ggml) builds with cmake and a C++17 toolchain; the smoke check uses ffmpeg
brew install cmake ffmpeg

# Cargo tools the gate runs
brew install cargo-nextest cargo-llvm-cov cargo-deny cargo-sort cargo-mutants
cargo install cargo-machete
```

On macOS, `scriber-engine` enables `transcribe-cpp`'s `metal` feature automatically. On Linux, `scriber-engine` builds CPU-only by default; pass `--features vulkan` (which forwards `transcribe-cpp/vulkan`) to enable Vulkan GPU acceleration, which requires Vulkan development headers, `glslc`, and `SPIRV-Headers` CMake config.

## Setup

```sh
lefthook install
cd apps/desktop && pnpm install --frozen-lockfile && pnpm exec playwright install chromium
```

## The speech model

```sh
bash scripts/fetch-model.sh
```

Scriber runs local Q8_0 GGUF models through `transcribe-cpp` (`parakeet-tdt-0.6b-v3-Q8_0.gguf`, ~740 MB; `Qwen3-ASR-1.7B-Q8_0.gguf`, ~2.19 GB; and `whisper-large-v3-turbo-Q8_0.gguf`, ~886 MB). The app selects and downloads the active catalog GGUF itself the first time it launches without a verified copy (under Automatic, keeping any byte-verified catalog model already installed in catalog order `Parakeet` / `Qwen` / `Whisper`, then choosing `parakeet-tdt-0.6b-v3` on qualified Metal or non-software Vulkan GPUs for supported European languages, else `whisper-large-v3-turbo`), showing progress and verifying its exact byte size and SHA-256 before using it; Record works once it is done. Each download reserves its own exclusive sibling partial (`<target>.part.<pid>.<seq>`) and atomically renames it into place only after size and SHA-256 match, so multiple apps or processes sharing a `model_folder` never corrupt each other's files or expose a half-written model. Any legacy `.bin` model files on disk are ignored and left untouched (never read, converted, or deleted).

`bash scripts/fetch-model.sh` downloads the pinned `whisper-large-v3-turbo-Q8_0.gguf` (886 MB) from a terminal into `~/Library/Application Support/com.jasonweddington.scriber/models/` (verifying size and SHA-256; idempotent, leaving any legacy `.bin` files untouched). Developer checks against a real model (never run by the gate):

- `bash scripts/smoke.sh`: speaks a sentence with `say`, converts it with `ffmpeg`, and runs `crates/scriber-engine/examples/smoke.rs` through `SpeechRuntime` with timings.
- `bash scripts/exit-check.sh [--control]`: checks on macOS that `Engine::shutdown()` cleanly frees a loaded Metal model before process exit (`--control` verifies that skipping shutdown aborts).
- `cargo run --release -p scriber-engine --example eval -- --dataset <manifest.json> --model <path> --out <dir>`: model-agnostic ASR evaluation driver against a dataset manifest.
- `cargo run --release -p scriber-engine --example extract -- <config.json>`: study-104 feature, Silero VAD (`vad_spans`), and stage-2 extractor.

An optional glossary, `vocabulary.txt` in the app data folder (one term per line, `#` comments), steers the spelling of names and jargon.

## The recording library

Each finished dictation with a transcript is kept in `library/<id>/` in the same folder: its transcript, its audio (AAC in M4A, made with macOS's `afconvert`; kept as WAV if that fails) and an `entry.json` with its title (the session's start, `2026-10-26 14:03:09`) and summary. The drawer lists them newest first; select one to read or copy its transcript, and New (or ⌘N) goes back to the recorder. The Library button in the band shows and hides the drawer.

Library titles and optional transcript post-processing come from a local [Ollama](https://ollama.com) server at `http://127.0.0.1:11434`. Scriber does not assume a built-in Ollama model: open Settings (the gear), go to **Local AI**, and choose a model from your installed Ollama models for **Title model** and/or **Post-processing model**. Until a title model is selected and a title arrives, or when Ollama is not running, an entry shows the first words of its transcript (its excerpt) instead, and no request is sent to Ollama for any Local AI job whose model is unset. The switch "Generate library titles with local AI (Ollama)" in Settings turns titles off for new recordings, and when Ollama is unavailable all four Local AI controls are disabled. Nothing is sent anywhere but that local server.

## Develop

```sh
cd apps/desktop && pnpm tauri dev    # the app, with hot reload
cd apps/desktop && pnpm dev          # the frontend alone in a browser, against the mock backend
bash scripts/gate.sh pre-commit      # the checks every commit runs
bash scripts/gate.sh full            # every check except mutation testing: coverage, audits, e2e
bash scripts/gate.sh release         # full plus mutation testing; release.sh runs it
```

## Install

```sh
bash scripts/install.sh
```

Builds the release app, verifies its signature (ad hoc in the default unconfigured install path, so it runs on the machine that built it) and installs it in `/Applications`. For Apple Developer ID signing, notarization, and distribution ZIP archiving (`--build-only`, `--notarize`, `--archive <zip>`), see the Verification section of `docs/tauri-design-notes.md`. The first Record asks for the microphone; allow it in the prompt (or later in System Settings, Privacy & Security, Microphone).

## Use the web app

Scriber can also run as a standalone web app (for example, installed on an iPad) backed by `crates/scriber-server` on your Mac. The browser captures audio from the device microphone, streams it over `/ws` to `scriber-server`, transcribes it locally with `transcribe-cpp`, and copies the finished transcript to the browser clipboard.

1. **Build the web frontend** from `apps/desktop` (emits `apps/desktop/dist-web` with the PWA manifest, icons and `capture-worklet.js`):

```sh
cd apps/desktop && pnpm build:web
```

2. **Run `scriber-server`** from the repository root with a shared token:

```sh
SCRIBER_TOKEN="replace-with-a-secret" cargo run -p scriber-server
```

Then open `http://localhost:8742` in a browser (or check `http://localhost:8742/healthz` for `ok`). For local development on `localhost` without a token, unset `SCRIBER_TOKEN` and set `SCRIBER_ALLOW_NO_TOKEN=1`.

3. **Enter the shared token on the Connect screen.** When `SCRIBER_TOKEN` is set, the first connection is refused with `4401` and the **Connect** dialog opens automatically with the current server URL pre-filled; enter the shared token and select **Connect**. You can change the server URL or token at any time from **Settings → Connect**. Credentials are stored in `localStorage` (`scriber.web.endpoint` and `scriber.web.token`, with an in-memory fallback when storage is unavailable).

4. **Install on an iPad.** Open your Scriber HTTPS URL in Safari on the iPad, tap **Share → Add to Home Screen**, and launch Scriber from the Home Screen. It opens in standalone mode with its app icon and hides Mac-only settings (global shortcuts, copy sound, vocabulary/learned file pickers, model folder and Mac input-device picker).

5. **HTTPS requirement for remote devices.** Browsers only expose microphone capture (`getUserMedia`) and async clipboard writes (`navigator.clipboard.write`) in secure contexts—either `http://localhost` for local development or `https://` for any remote host—so put a TLS-terminating reverse proxy in front of `scriber-server` before connecting from an iPad or another machine.

Environment settings for `scriber-server`:

- `SCRIBER_BIND`: bind address and port (default `127.0.0.1:8742`).
- `SCRIBER_TOKEN`: shared secret required in the WebSocket `hello` frame; startup fails when unset or empty unless `SCRIBER_ALLOW_NO_TOKEN=1`.
- `SCRIBER_ALLOW_NO_TOKEN`: set to `1` to allow tokenless local development (ignored when a non-empty `SCRIBER_TOKEN` is set).
- `SCRIBER_DATA`: engine data folder (default `$HOME/Library/Application Support/com.jasonweddington.scriber-server`, isolated from the desktop app's folder).
- `SCRIBER_MODEL_FOLDER`: optional absolute path persisted into `settings.json` at startup so the server can share or store the catalog GGUF model folder.
- `SCRIBER_WEB_DIR`: directory of built static web assets (default `apps/desktop/dist-web` relative to the working directory).

## Release

```sh
./release.sh
```

Derives the next version from the conventional-commit history, sets it in every manifest, writes `CHANGELOG.md`, tags and pushes.

## Using the engine from another Rust app

`crates/scriber-engine` is the whole capability (microphone capture, local `transcribe-cpp` GGUF transcription, catalog model downloads and verification) as a library with no Tauri and no async runtime; this app is one client of it. Depend on it from git:

```toml
[dependencies]
scriber-engine = { git = "https://github.com/<owner>/scriber" }
# On Linux, opt in to Vulkan GPU acceleration (macOS enables Metal automatically):
# scriber-engine = { git = "https://github.com/<owner>/scriber", features = ["vulkan"] }
```

Record, then stop and wait for the text. Forward events to a channel: the callback must never call the engine.

```rust,no_run
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use scriber_engine::{Engine, EngineConfig, Event};

fn run(engine: &Engine) -> Result<(), scriber_engine::EngineError> {
    engine.record()?;
    std::thread::sleep(Duration::from_secs(5)); // the user speaks
    let text = engine.stop_and_wait(Duration::from_secs(60))?;
    println!("{text}");
    Ok(())
}

fn main() -> Result<(), scriber_engine::EngineError> {
    let (tx, rx) = mpsc::channel::<Event>();
    let tx = Mutex::new(tx);
    let events = Arc::new(move |e: Event| {
        let _sent = tx.lock().map(|tx| tx.send(e));
    });
    let engine = Engine::open(EngineConfig::new("/path/to/my-app/scriber"), events);
    // The selected catalog GGUF model downloads the first time; rx shows its progress.
    let result = run(&engine);
    let _report = engine.shutdown();
    drop(rx);
    result
}
```

Call `engine.shutdown()` on every path before the process exits: on macOS ggml's Metal device aborts the process at exit while a model context is still alive unless the engine is shut down first (dropping the handles is not enough).

The recording library is off by default in the engine; set `EngineConfig::library` to keep finished sessions (and `ollama_url` and `summary_model` to point the summaries elsewhere), then read it with `engine.library()`, `library_transcript(id)` and `library_copy(id)`.

Two calls help speech hints and AI cleanup when your app knows more than the microphone does (cleanup runs on a local Ollama model and is switched on with `Settings::cleanup`; the standalone Scriber app never calls either). `engine.set_ranked_terms(vec![RankedTerm::Term(AppTerm { term, spoken }), RankedTerm::UserVocabulary, ...])` supplies your app's priority-ordered terminology, retaining up to 200 unique valid explicit `AppTerm` entries of up to 64 characters each (with an optional spoken form such as `vortac-lead`, spoken `"vortac lead"`) and splicing the user's live glossary (`vocabulary.txt` + `learned.txt` under `VocabularyOrder`) wherever `RankedTerm::UserVocabulary` is placed (omitting the user glossary if the marker is absent, including when you pass an empty `vec![]`); the merged list is deduplicated case-insensitively keeping first occurrence, feeds per-model budgeted speech hints and AI cleanup (capped at 200 entries), and never enters `learned.txt` or `vocabulary.txt`. Call `engine.clear_ranked_terms()` to clear the override and restore standalone Scriber's default glossary policy. To extract jargon from conversation turns using the engine's resolved `LexiconSource` and rank it yourself, call `engine.extract_terms(&turns, max)` or use the re-exported `scriber_engine::context` helpers (`context::terms`, `context::spoken_forms`, `context::MAX_TERMS`). `engine.set_context(turns)` takes your app's recent conversation turns as plain text, oldest first and newest last, and `clear_context()` forgets them: under `set_ranked_terms`, raw turns supply bounded recent-context hints for models that support them and `RecordedContext.turns` in `context.json` without silently appending unranked `context::terms`; without a ranked override, deterministic extraction still appends up to 30 unseen jargon terms to cleanup and structured-vocabulary hints. Both are kept in memory until you replace them, survive New and Discard, are legal in every phase (even after shutdown), never touch `learned.txt` or `vocabulary.txt`, and are recorded in each library entry's `context.json` when the library is on. `docs/design.md` has the exact rules.

`EngineConfig::model` defaults to `ModelSource::Catalog`, which resolves and byte-verifies the selected pinned Q8_0 GGUF model in `settings.json`'s `model_folder` (`<data_dir>/models` when unset) and downloads it when missing using an exclusively reserved sibling partial and atomic rename (safe for concurrent processes sharing a model folder). To point catalog downloads at mirrors while keeping the pinned byte sizes and SHA-256 hashes, set `EngineConfig::catalog_mirrors` (`BTreeMap<SpeechModel, String>`). To use a caller-owned or read-only GGUF file already on disk without downloading, writing, or relabeling it, pass `ModelSource::Local { model, path }`:

```rust,no_run
use std::path::PathBuf;
use scriber_engine::{EngineConfig, ModelSource, SpeechModel};

let mut config = EngineConfig::new("/path/to/my-app/scriber");
config.model = ModelSource::Local {
    model: SpeechModel::WhisperLargeV3Turbo,
    path: PathBuf::from("/path/to/whisper-large-v3-turbo-Q8_0.gguf"),
};
```

Under `ModelSource::Local`, `catalog_mirrors` and `settings.json`'s `speech_model` preference are ignored and `engine.download_model()` returns `EngineError::Refused(DictationError::LocalModel)`. Embedders can also pin a live compute device via `EngineConfig::device_selection` (`DeviceSelection::parse("<metal|vulkan>@<dddd:bb:dd.f>")`, validated against `compute_devices()`) or manage loading and unloading explicitly with `EngineConfig::model_lifecycle = ModelLifecycle::Managed` (`engine.model_status()`, `download_model()`, `load_model()`, `unload_model()`). `docs/design.md` (Engine API) has the threading contract and the rest.

## Documentation

- `docs/design.md`: the app's spec and the bridge contract between the webview and Rust.
- `docs/quality-gates.md`: what each gate catches and why it exists.
- `docs/tauri-design-notes.md`: patterns for Tauri 2 apps on macOS.
- `AGENTS.md`: how an AI coding agent should work in this repository.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT), at your option. Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in Scriber by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
