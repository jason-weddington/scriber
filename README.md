# Scriber

A macOS dictation app built with Rust, Tauri 2 and Svelte 5. Click New, Record, talk, Pause, think, Resume, talk more, then Done: the transcript appears in the window and is already on the clipboard. Transcription is local, with whisper.cpp (`large-v3-turbo`) on the GPU through Metal; nothing leaves the Mac. Every finished dictation is kept in a library, a drawer on the left of the window, titled by when it started, with a short title written by a local model and its audio as M4A. `docs/design.md` has the details.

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

# whisper.cpp builds with cmake; the smoke check uses ffmpeg
brew install cmake ffmpeg

# Cargo tools the gate runs
brew install cargo-nextest cargo-llvm-cov cargo-deny cargo-sort cargo-mutants
cargo install cargo-machete
```

## Setup

```sh
lefthook install
cd apps/desktop && pnpm install --frozen-lockfile && pnpm exec playwright install chromium
```

## The speech model

```sh
bash scripts/fetch-model.sh
```

The app downloads `ggml-large-v3-turbo.bin` (1.6 GB) itself the first time it launches without it, showing the progress, and verifies its size and SHA-256 before using it; Record works once it is done. The script does the same from a terminal, into `~/Library/Application Support/com.jasonweddington.scriber/models/`, where the app looks for it. `bash scripts/smoke.sh` then checks the real model end to end: it speaks a sentence with `say`, converts it with ffmpeg and prints what the engine's Whisper adapter hears, with timings.

An optional glossary, `vocabulary.txt` in the same folder (one term per line, `#` comments), steers the spelling of names and jargon.

## The recording library

Each finished dictation with a transcript is kept in `library/<id>/` in the same folder: its transcript, its audio (AAC in M4A, made with macOS's `afconvert`; kept as WAV if that fails) and an `entry.json` with its title (the session's start, `2026-10-26 14:03:09`) and summary. The drawer lists them newest first; select one to read or copy its transcript, and New (or ⌘N) goes back to the recorder. The Library button in the band shows and hides the drawer.

Library titles come from a local [Ollama](https://ollama.com) server, if one is running at `http://127.0.0.1:11434` with the `qwen3.8:27b-mlx` model (`ollama pull qwen3.8:27b-mlx`). Until a title arrives, or when Ollama is not running, an entry shows the first words of its transcript instead. The switch "Generate library titles with local AI (Ollama)" in Settings (the gear) turns titles off for new recordings. Nothing is sent anywhere but that local server.

Post-processing (the cleanup pass, off by default) can instead ask Claude: Settings' "Cleanup backend" offers "Claude (Sonnet, via the claude CLI)", which keeps one `claude -p` session of your own [Claude Code](https://docs.anthropic.com/en/docs/claude-code) running (installed and logged in; Scriber looks for `claude` on `PATH`, in `~/.local/bin`, `~/.claude/local`, `/opt/homebrew/bin` and `/usr/local/bin`). This is the one setting that sends text off the Mac: each transcript goes to Anthropic on your account, about $0.0025 per cleanup. It is never chosen for you, and the web server never offers it. To check it by hand (the tests never run the real CLI): choose Claude, turn post-processing on, dictate a sentence with a vocabulary term misheard, and confirm the transcript comes back corrected, that `ps -ax | grep "claude -p"` lists one session, and that it is gone after quitting or switching back to Local AI.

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

Builds the release app, verifies its signature (ad hoc, so it runs on the machine that built it) and installs it in `/Applications`. The first Record asks for the microphone; allow it in the prompt (or later in System Settings, Privacy & Security, Microphone).

## Use Scriber from Claude Code or Kiro CLI

`scriber-mcp` is a [Model Context Protocol](https://modelcontextprotocol.io) server: an AI coding agent in your terminal launches it and gets three tools.

- `dictate`: records you from the Mac's microphone until you pause (2.5 s of silence by default) or two minutes pass, transcribes it on the Mac, and gives the agent the text. Ask the agent to "take dictation" or "let me say it"; it tells you to start talking.
- `search_recordings`: searches the Scriber app's library (dictations and meetings) by words in their summary or transcript.
- `get_recording`: one recording's transcript, plus its notes when it is a meeting.

**Privacy.** Transcription happens on your Mac, but whatever a tool returns (a dictation, a search result, a transcript, meeting notes) goes to the agent, so it is sent to the agent's model provider like the rest of your conversation. The library tools only read the app's data folder; they never change it.

Install it (builds a release binary and copies it to `~/.local/bin/scriber-mcp`):

```sh
bash scripts/install-mcp.sh
```

**Claude Code.** Add it for the current project, or with `--scope user` for every project:

```sh
claude mcp add scriber -- ~/.local/bin/scriber-mcp
claude mcp add --scope user scriber -- ~/.local/bin/scriber-mcp
```

Claude Code's tool timeouts for a stdio server are far longer than `dictate`'s 10-minute cap, but it moves a tool call still running after two minutes to a background task (`CLAUDE_CODE_MCP_AUTO_BACKGROUND_MS`, per its environment-variable reference), so set `max_seconds` under 120 if you want the transcript in the same turn.

**Kiro CLI.** Add the server to `~/.kiro/settings/mcp.json` (every workspace; the Kiro IDE shares this file) or to `.kiro/settings/mcp.json` in a project, with the absolute path to the binary:

```json
{
  "mcpServers": {
    "scriber": {
      "command": "/Users/<you>/.local/bin/scriber-mcp",
      "args": []
    }
  }
}
```

This follows Kiro's MCP configuration page (kiro.dev/docs/mcp/configuration) as of December 2026; check it if your Kiro CLI version reads another location.

**The microphone.** macOS asks for microphone access on behalf of the terminal app that started the agent (Terminal, iTerm2, Ghostty, ...), not Scriber, the first time `dictate` runs; allow it there, or later in System Settings, Privacy & Security, Microphone.

**The speech model.** `dictate` uses the model the Scriber app downloaded (`~/Library/Application Support/com.jasonweddington.scriber/models/ggml-large-v3-turbo.bin`). Without it, it says so and starts its own 1.6 GB download; open the Scriber app once, or run `bash scripts/fetch-model.sh`, instead. `scriber-mcp` keeps its own session and settings in `~/Library/Application Support/com.jasonweddington.scriber-mcp`, apart from the app's, so the two can run at once. `dictate` takes `cleanup: true` to tidy the transcript with your local Ollama model, and `terms` (names and jargon) to spell right.

## Use the web app

Scriber can also run as a standalone web app (for example, installed on an iPad) backed by `crates/scriber-server` on your Mac. The browser captures audio from the device microphone, streams it over `/ws` to `scriber-server`, transcribes it with local Whisper, and copies the finished transcript to the browser clipboard.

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
- `SCRIBER_MODEL_FOLDER`: optional absolute path persisted into `settings.json` at startup so the server can share or store the Whisper model folder.
- `SCRIBER_WEB_DIR`: directory of built static web assets (default `apps/desktop/dist-web` relative to the working directory).

## Release

```sh
./release.sh
```

Derives the next version from the conventional-commit history, sets it in every manifest, writes `CHANGELOG.md`, tags and pushes.

## Using the engine from another Rust app

`crates/scriber-engine` is the whole capability (microphone capture, local Whisper transcription, the model's download and verification) as a library with no Tauri and no async runtime; this app is one client of it. Depend on it from git:

```toml
[dependencies]
scriber-engine = { git = "https://github.com/<owner>/scriber" }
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
    // The model downloads (1.6 GB) the first time; rx shows its progress.
    let result = run(&engine);
    let _report = engine.shutdown();
    drop(rx);
    result
}
```

Call `engine.shutdown()` on every path before the process exits: on macOS whisper.cpp's Metal context aborts the process at exit unless the engine is shut down first (dropping the handles is not enough).

The recording library is off by default in the engine; set `EngineConfig::library` to keep finished sessions (and `ollama_url` and `summary_model` to point the summaries elsewhere), then read it with `engine.library()`, `library_transcript(id)` and `library_copy(id)`.

Two calls help the AI cleanup pass when your app knows more than the microphone does (cleanup runs on a local Ollama model and is switched on with `Settings::cleanup`; the standalone Scriber app never calls either). `engine.set_context(turns)` takes your app's recent conversation turns as plain text, oldest first and newest last: deterministic code pulls the jargon out of them (words like `StreamRecorder`, `qwen3.8`, `kb_search` or `GTD`, and words an attached dictionary does not know), keeps at most 30 and adds them to the cleanup glossary, and `clear_context()` forgets them. `engine.set_terms(vec![AppTerm { term, spoken }])` (v0.12.0 and later) supplies terms your app always knows, such as project, people or tool names, each with an optional spoken form: the list order is the priority, up to 50 terms of 64 characters, written forms go into Whisper's prompt (in a fixed 200-character share) and into the cleanup glossary, and a spoken form tells the cleanup model how the speaker says it (`vortac-lead`, spoken "vortac lead"); `clear_terms()` forgets them. Both are kept in memory until you replace them, are legal in every phase, never touch `learned.txt` or the vocabulary file, and are recorded in each library entry's `context.json` when the library is on. `docs/design.md` has the exact rules.

`EngineConfig::model` takes `ModelSource::Local(path)` to use a model file already on disk (nothing is downloaded), or `ModelSource::Download(Source { url, bytes, sha256 })` for a mirror; the default downloads `large-v3-turbo` from Hugging Face. `docs/design.md` (Engine API) has the threading contract and the rest.

## Documentation

- `docs/design.md`: the app's spec and the bridge contract between the webview and Rust.
- `docs/quality-gates.md`: what each gate catches and why it exists.
- `docs/tauri-design-notes.md`: patterns for Tauri 2 apps on macOS.
- `AGENTS.md`: how an AI coding agent should work in this repository.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT), at your option. Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in Scriber by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
