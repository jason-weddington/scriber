# Quality gates

The rule: **start strict, relax only on evidence.** Every check starts at its strictest setting, and a relaxation needs a recorded reason next to it. Quality is enforced by deterministic checks that run on every commit (mutation testing, the slowest check, runs only in `gate.sh release`, from release.sh), because an agent (or a person) that writes code fast needs a verdict that does not depend on anyone's attention. This file says what each gate catches and what it costs; `scripts/gate.sh` is the definition.

## One gate, every surface

`scripts/gate.sh <mode>` is the only definition of the gate. lefthook calls it for the git hooks (`pre-commit`, `pre-push`), CI or an agent harness calls `gate.sh full`, and release.sh calls `gate.sh release`. Because every surface runs the same script, an agent driven by commit hooks and one driven by a gate command are held to exactly the same bar, and the hooks cannot drift from CI. Steps run in order and stop at the first failure, naming the step.

- `pre-commit`: the per-commit checks, fast enough to run on every commit.
- `pre-push`: pre-commit plus the slow ones (coverage, doctests, audits, e2e; no mutation testing).
- `full`: everything except mutation testing, never skipped, for CI and agent harnesses.
- `release`: full plus mutation testing over the whole core, engine and server production source; release.sh runs it.

### Hooks check, never fix

Every step is a checker; none rewrites a file. When `fmt` fails, run `cargo fmt --all` yourself and commit again. A fixer hook (`--fix`, a formatter in write mode, `end-of-file-fixer`) mutates files and exits non-zero on its first run. A person or a retrying agent absorbs that. An agent that commits once does not: the hook rewrites its finished work after the commit step, the commit fails or lands half-formatted, and the unit of work is lost or corrupted. A checker fails the same way every time and leaves the tree alone, so the failure is a clean retry trigger. Never use `--no-verify`.

### Docs-only changes skip the heavy steps

A change that touches only `docs/**` and top-level `*.md` skips clippy, tests, coverage and the rest; `scripts/docs-only.sh` decides. It fails safe: any other path, an unreadable diff or an unknown base re-enables everything. The cheap checkers (fmt, typos, gitleaks) always run. The point is that documentation edits stay cheap enough to go straight to main without anyone being tempted to skip the gate.

## The gate table

| Step | What it catches | Cost |
|---|---|---|
| `cargo fmt --check`, `cargo sort --check` | Style and manifest drift that turns diffs into noise | Seconds |
| `typos` | Misspelled identifiers and docs, which become permanent API | Seconds |
| `gitleaks` | Secrets committed once and public forever; the commit hook scans staged changes, push and full scan the tree | Seconds |
| `check-architecture.sh` | Violations of the layering rules (Tauri, async runtimes or `axum` in the core or the engine, logic in the adapter, `@tauri-apps` imported outside `bridge.ts`, `#[allow]`) | Seconds |
| `selftest-checks.sh` | A custom check that has silently stopped checking (including real locked `tokio` and `axum` plants in both protected crates) | Seconds |
| `test-install-signing.sh` | Regressions in `scripts/install.sh`, `scripts/sign-mac.sh`, and `scripts/sparkle.sh` (CLI parsing, ad-hoc default, Developer ID config parsing and precedence, keychain unlock privacy under xtrace, pinned Sparkle 2.10.1 SHA-256 verification and `Info.plist` injection including `SUVerifyUpdateBeforeExtraction` and `SURequireSignedFeed`, inside-out nested Sparkle signing/verification, notarization validation, round-trip archiving and cleanup) using isolated `PATH` stubs and real Node without Apple tools, credentials, a GUI or `/Applications` writes | Seconds |
| `test-mac-updates.sh` | Regressions in `scripts/publish-mac-update.sh` (dual-channel `stable`/`preview` ordering, non-head tag reuse rejection, monotonic numeric build and reserved-build rejection, concurrent compare-and-swap promotions under per-channel locking, SSH and local origin transactions, interrupted upload preservation, corrupted served-byte rejection, independent Sparkle 2.10.1 Ed25519 feed and enclosure verification, tampered channel-head rejection, pre-upload Team ID/channel/key/architecture/minimum-macOS checks, candidate publication and exact-byte live promotion, same-key host-to-host feed transitions, and stale lock recovery) using runtime-generated Node Ed25519 keys, isolated `PATH` stubs, and ephemeral loopback HTTP origins on Linux and macOS | Seconds |
| `clippy` (both workspaces, `-D warnings`, `--locked`) | Bug classes the compiler accepts, plus the lint table below; `--locked` keeps the lockfile honest | Tens of seconds |
| Core, engine and server tests via `cargo llvm-cov nextest --no-report` | Behaviour regressions, in an instrumented build shared with coverage | Minutes cold, seconds warm |
| Workspace tests under `TZ=Pacific/Chatham LANG=de_DE.UTF-8` | Hidden dependence on the machine's time zone or locale | One more test run |
| Frontend: `pnpm install --frozen-lockfile`, `svelte-check --fail-on-warnings`, `eslint --max-warnings 0`, unit tests | Type errors and warnings in templates, lint debt, a lockfile that disagrees with `package.json` | Tens of seconds |
| Rust line coverage floor (pre-push) | Code that no test executes across core, engine and server (100% floor) | A test run in the warm tree |
| Doctests (pre-push) | Documentation examples that no longer compile; nextest does not run doctests | Seconds to a minute |
| `cargo mutants` over the core, engine and server production source, zero survivors (release) | The same, over everything, so nothing escapes for long | Longest step |
| `cargo machete`, `cargo deny check`, `pnpm audit --prod` | Unused dependencies, licences, advisories, unexpected registries, vulnerable frontend packages | Seconds |
| Playwright e2e with axe, frontend coverage floor, `vite build` | UI regressions against the mock, accessibility violations, untested frontend code, a bundle that does not build | Minutes |

### Why these are worth their cost

**Mutation testing** is the one gate whose cost deserves care. Coverage proves a line ran, not that anything asserted on it; a mutant (a flipped comparison, a deleted statement) that survives proves the tests would pass with the logic broken. Zero survivors is the only bar that does not erode: any tolerated number invites the next one. It is slow, so it runs only as the last check before a release (`gate.sh release`, from release.sh), over the whole core, engine and server production source. Mutation copies of the tree go under `target/mutants-tmp` rather than the system temp directory, so concurrent gates cannot fill a small tmpfs, and run six jobs in parallel. Before `step mutants` in release mode, `scripts/gate.sh` resets `target/mutants-tmp` and passes command-local Cargo overrides (`CARGO_INCREMENTAL=0`, `CARGO_PROFILE_DEV_DEBUG=0`, and `CARGO_PROFILE_TEST_DEBUG=0`) to disable incremental builds and dev/test debuginfo only for `cargo mutants`, preventing unpacked `.rcgu.o` file explosion across per-worker target directories on macOS without changing workspace `Cargo.toml` profiles. Because survivors found only at release cost a fix and a full rerun, every change to `crates/` also mutation-tests its own diff before it is finished (`cargo mutants --in-diff`, using the same Cargo overrides; see AGENTS.md); that is a step the author runs, not a hook, so commits and pushes stay fast.

**The time-zone and locale rerun** runs the whole core suite a second time under an unusual zone (a 45-minute offset with its own DST rules) and a decimal-comma locale. Code that formats or parses dates, numbers or sorted strings works on the author's machine and fails on a user's; the rerun catches it on the author's machine. The cost is one more test run, paid only because the suite is fast.

**One shared instrumented build tree.** Plain `cargo nextest run` and `cargo llvm-cov nextest` use different target directories, so the dependency graph and every test binary compile twice, and cargo's build lock serialises anything sharing a tree. Pre-commit therefore runs `cargo llvm-cov nextest --no-report` (build instrumented, run every test, write no report), and pre-push's coverage step reruns the tests in that same tree with `--fail-under-lines`, and doctests run with `CARGO_TARGET_DIR=target/llvm-cov-target`. Measured on a cold tree this took the combined gate down about a quarter and halved the disk used. Two traps are worth recording. Coverage must rerun the tests rather than call `cargo llvm-cov report`: the merged profile data survives the raw data being deleted, so a report-only step can pass a push on the coverage of an older commit, silently. And the instrumented build locks its own directory while clippy locks `target/`, so the two run in parallel instead of fighting over one lock (an agent that backgrounded its gate to avoid that contention lost its work when its turn ended).

**Coverage floors only ratchet up.** The floor starts at the measured value (at least 98 for Rust) and is raised whenever coverage climbs, never lowered. A floor that can move down is a suggestion. The frontend floor works the same way, measured from the Playwright runs with the mock excluded so the mock cannot inflate it.

**`#[expect(lint, reason = "...")]` instead of `#[allow]`.** `clippy::allow_attributes` and `allow_attributes_without_reason` are denied, so every exception carries a written reason, and an exception that stops being needed fails the build instead of lingering. `check-architecture.sh` also bans a bare `#[allow]` anywhere, including generated-code corners.

**The self-test proves custom checks fail.** A custom check that greps for a violation is only as good as its pattern, and a broken pattern passes everything. `scripts/selftest-checks.sh` plants one violation of each rule in a scratch copy and asserts the check exits non-zero. Every new `check-*.sh` gets a selftest case in the same commit. Run checks as scripts (`bash ./scripts/check-x.sh`), not by typing their inner commands, because `grep` in an interactive shell and `grep` in a script can be different programs with different regex dialects: use POSIX classes (`[[:blank:]]`) in anything a script executes.

**Nextest hard timeouts.** `.config/nextest.toml` sets `slow-timeout = { period = "30s", terminate-after = 4 }`, so a hung test is killed after two minutes instead of stalling the gate indefinitely. It matters most with fake clocks, which turn a would-be hang into a hot loop.

**Frozen lockfiles everywhere.** `--locked` for cargo and `--frozen-lockfile` for pnpm mean the gate builds exactly what is committed. `cargo deny` runs for each cargo workspace, because it does not look upward for a policy and the app's workspace has its own lockfile.

### Recorded relaxations

- **The engine's device adapter and thin native `transcribe-cpp` FFI boundary are not measured or mutated.** `crates/scriber-engine/src/device.rs` (cpal) and `crates/scriber-engine/src/speech_runtime/native.rs` (asset- and backend-dependent `transcribe-cpp` FFI: live device enumeration, native model/session loading, and Silero VAD `vad_spans`) need a microphone and real GGUF speech/VAD models plus a real backend that the gate never has. In `scripts/gate.sh`, the coverage step excludes them and the engine's `examples/` (`smoke`, `exit_check`, `extract`, and `eval`) via `--ignore-filename-regex 'crates/scriber-engine/(src/(device\.rs|speech_runtime/native\.rs)|examples/)'`, and `.cargo/mutants.toml` excludes `crates/scriber-engine/src/device.rs`, `crates/scriber-engine/src/speech_runtime/native.rs`, `crates/scriber-server/src/tests.rs`, and `crates/scriber-server/src/tests/**/*.rs`. All model-free runtime logic in `crates/scriber-engine/src/speech_runtime.rs` (device selector parsing and PCI matching, hint/option mapping, timed/untimed output conversion, streaming SHA-256 verification, and lifecycle/retarget rules) stays measured and in mutation scope, held alongside every other file in `scriber-core`, `scriber-engine` (`lib.rs` included), and `scriber-server` to the 100 % line coverage floor and zero surviving mutants. `scripts/smoke.sh` exercises the native runtime on a Mac, and `scripts/exit-check.sh` checks that `exit()` after `Engine::shutdown` does not abort with the Metal model loaded (`--control` also proves that it aborts without the shutdown). The field check, on the Mac: quit Scriber with Cmd-Q once while idle with the model warm, once while recording and once during a transcription, and confirm that no new `Scriber*.ips` appears in `~/Library/Logs/DiagnosticReports/` and no crash dialog shows.
- **Root workspace `clippy`, `nextest`, and coverage run with default features (not `--all-features`).** `scriber-engine`'s opt-in `vulkan` feature forwards `transcribe-cpp/vulkan` and needs Vulkan development headers, `glslc`, and `SPIRV-Headers` CMake config, so normal gate hosts are not required to install the Vulkan toolchain. `apps/desktop` still runs `clippy --all-features`, and root `cargo deny check` sets `[graph] all-features = true` in `deny.toml` so the full feature graph (including `vulkan`) is still audited for advisories, licences, sources, and duplicate versions. Optional backend and real-model runs are verified separately from host-default compilation and feature resolution.
- **`cargo deny` looks at two targets only, with one build-time duplicate skip in the root workspace.** The root `deny.toml` sets `[graph] all-features = true` and `targets = ["aarch64-apple-darwin", "x86_64-unknown-linux-gnu"]` (the shipped Mac and the gate host): the engine's audio and TLS crates carry per-platform trees (Windows, wasm, Android) that never ship and would otherwise fail the duplicate-version ban. One build-time duplicate remains on those targets (`syn@2.0.119`, behind `openssl-macros <- openssl <- native-tls <- ureq <- scriber-engine`), skipped by exact version with its dependency path as the reason while `multiple-versions` stays `deny`. `apps/desktop/deny.toml` allows `multiple-versions` for Tauri's dependency tree and ignores four Linux-only unmaintained GTK3/D-Bus advisories that do not compile on macOS.

## The lint table

The core runs the strictest table we know, as `[workspace.lints]` in the root `Cargo.toml`; `src-tauri` is a separate workspace and carries its own copy, relaxed only where Tauri's generated code trips a lint, with a `reason`.

- **`unsafe_code = forbid`.** Memory safety is the reason to use Rust. Isolating unsafe behind a dependency is a decision, not a convenience.
- **`missing_docs`, `unreachable_pub` deny.** Public items explain themselves, and visibility is as narrow as it can be, which keeps the surface a refactor must respect small.
- **`unused_results`, `let_underscore_must_use`.** A discarded `Result` or return value is a dropped error; the lint makes the discard explicit.
- **`clippy::all` and `pedantic`.** Broad bug and clarity coverage; pedantic's noisier members are the ones that find real defects in a young codebase.
- **`unwrap_used`, `expect_used`, `panic`, `todo`, `unimplemented`, `unreachable`.** Production paths return errors; they do not abort. Tests may unwrap, via `clippy.toml`.
- **`indexing_slicing`, `string_slice`.** Out-of-range indexing and slicing mid-character panic at runtime; use `get` and checked boundaries.
- **`arithmetic_side_effects`, `as_conversions`.** Silent overflow and truncating casts produce wrong numbers with no error. This forces `checked_` and `saturating_` operations and `try_from`, and release profiles keep `overflow-checks = true` for whatever remains.
- **`wildcard_enum_match_arm`.** Adding an enum variant must force every match to decide what it means, instead of falling into a catch-all.
- **`dbg_macro`, `print_stdout`, `print_stderr`.** Debug output and stray prints do not ship; use the app's logging.
- **`shadow_unrelated`.** A shadowed name that means something else is a bug waiting for an edit.
- **`missing_assert_message`.** A failing assertion says what was being checked.
- **`tests_outside_test_module`.** Tests live where the test attributes and lint relaxations apply.
- **`clippy.toml` `disallowed-methods`** bans `std::process::exit` (skips destructors and the lifecycle handlers) and `std::env::set_var` / `remove_var` (unsound with threads).

## Relaxing a gate

Start strict and keep the setting there. Relax a gate only when you have evidence that it is wrong for this code: a measured false-positive rate, a lint that fires on generated code you cannot change, a check that costs more than the defects it has caught. Then relax the narrowest thing (one lint on one item, not the table; one file in a mutants exclusion, not the step), and write the reason next to the setting where the next reader will see it: the `reason = "..."` on the `#[expect]`, a comment above the line in `deny.toml`, `gate.sh` or `lefthook.yml`, the measured number beside a coverage floor. A relaxation with no recorded reason gets reverted. Never relax a gate to get a single commit through; fix the cause, or record why the gate is wrong.
