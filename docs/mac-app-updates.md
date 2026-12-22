# Check for and install Scriber updates on Mac

**Use a static HTTPS appcast feed and Sparkle 2 for signed Mac bundle updates.** Sparkle 2 is an open-source, MIT-licensed macOS updater bundled inside `Scriber.app` (`Contents/Frameworks/Sparkle.framework`), needing no separate installation. Scriber owns the Settings UI, channel policy, and safe-to-quit gate; Sparkle owns feed parsing, EdDSA and Apple code-signature verification, macOS installation authorization, bundle replacement, and relaunch. Pin an exact Sparkle 2 release verified by SHA-256 and review its bundled XPC and helper components before packaging.

## Crate and boundary layout

Keep `crates/scriber-core` pure Rust with zero I/O, Tauri, or AppKit dependencies: it owns the updater state model, the opt-in preference (`auto_check_updates`, default `false` in `settings.json`), install-blocker rules, and bridge JSON shapes.

Keep `crates/scriber-engine` platform-neutral and Sparkle-free so `scriber-server` and non-desktop Rust embedders on Linux and macOS stay unaffected; add in-flight tracking for library `Encode` and `Summary` jobs plus an atomic install-readiness gate (`try_begin_update_install` / `cancel_update_install`).

Isolate the macOS-only Objective-C/Sparkle FFI (`SPUUpdater`, custom `SPUUserDriver`, `Info.plist` reader, and native wake/foreground observers) in a small macOS-only crate under `apps/desktop` depended on only by `apps/desktop/src-tauri`, keeping `apps/desktop/src-tauri/src/lib.rs` thin and within `scripts/check-architecture.sh`’s 520-line ceiling.

Scriber Web (`VITE_SCRIBER_BACKEND=web`) hides Updates entirely; local and open-source desktop builds without embedded feed metadata disable update controls and never self-enroll.

## Publisher, channels, and ordering

Scriber uses its own bundle identifier (`com.jasonweddington.scriber`), its own independent Stable and Preview EdDSA Sparkle keys, and independent Stable and Preview HTTPS appcast feeds. Packaging injects `CFBundleVersion` (a strictly monotonic numeric build number per channel), `SUFeedURL`, `SUPublicEDKey`, and channel metadata from out-of-repo release config (extending `~/.config/scriber/signing.env` or an explicit config file). Keep all publisher URLs, signing identities, Team IDs, and private keys out of the repository, and keep `./release.sh` (source tags and public Git push) separate from Mac binary publishing.

Never use commit counts, hashes, or timestamps to decide precedence: after Stable `0.21.0` build `30` and Preview `0.22.0` build `80`, tagging Stable `0.21.1` from `0.21.0` plus a fix publishes as Stable build `31`, then carries the fix to `main` while Preview `80` remains on Preview. Reject tag reuse and non-increasing promotions against the current channel head, including racing publishers. An older feed cannot downgrade an installed build. No in-app channel switch is included in this slice.

## Hosting and feed transitions

Serve immutable versioned Mac archives and `no-cache` per-channel appcasts over HTTPS, keeping channel paths cleanly separated (`<base>/{stable,preview}/appcast.xml`, `<base>/{stable,preview}/candidate-appcast.xml`, and `<base>/{stable,preview}/releases/<version>-b<build>/...`). Inject each channel’s URL at packaging time with no staging or private feed URLs in shipped open-source defaults.

When migrating feeds between hosts (for example from a staging HTTPS host to an S3 bucket at launch), publish one final signed transition build through each active channel on the old host carrying that channel’s new `SUFeedURL`, preserving channel build numbering and EdDSA signing trust. Verify an installed build on the old host updates to the transition build and then checks its own channel on the new host.

## Signing, notarization, and trust continuity

Upgrade `scripts/sign-mac.sh` to sign nested Sparkle components inside-out (`Installer.xpc`, `Downloader.xpc`, `Autoupdate`, `Updater.app`, `Sparkle.framework`, then `Scriber.app`) with hardened runtime (`--options runtime`) and secure timestamps (`--timestamp`), then verify deep/strict signatures (`codesign --verify --deep --strict --verbose=4`), Apple notarization (`Accepted`), stapling (`xcrun stapler validate`), and Gatekeeper assessment (`spctl --assess -vvv --type execute`).

Verify signing, notarization, and publisher transitions separately. If moving to a different Apple Team ID, treat that identity change separately from any hosting move: verify the trust transition from an installed build first, and distribute a verified manual installer if the installed updater cannot authenticate the new publisher. Never bypass identity checks.

## Trust starts at installation

Existing ad-hoc builds and earlier packages without an embedded feed URL and public key cannot self-enroll from a feed response. Install the first updater-enabled Stable or Preview package manually from the authenticated distribution point and verify its expected Developer ID, `com.jasonweddington.scriber` bundle ID, and notarization.

Publishing follows a strict order: sign nested code inside-out and the outer app, notarize and staple the bundle, archive those exact final bytes (`ditto -c -k --keepParent`), EdDSA-sign the archive and appcast with the channel key, upload the immutable archive first, verify the served bytes, and only then atomically advance that channel’s signed appcast while keeping the previous package available.

Require signed feed and archive verification before extraction, and require Sparkle’s Apple code-signing check (bundle ID, expected Developer ID team, Apple chain, nested code, build number, architecture, and minimum macOS version) before executing or replacing. Do not relax this check for Preview.

## Check and install (Settings-only)

In Mac **Settings › Updates**, show installed version, build number, channel, and last successful check. Automatic checks are opt-in (default off), scheduled natively every 24 hours (never a hidden webview timer, because macOS suspends hidden WebContent when Scriber sits in the menu bar), with one catch-up at launch, wake (`NSWorkspaceDidWakeNotification`), or foreground (`NSApplicationDidBecomeActiveNotification`) and bounded retries after failure.

Manual **Check for updates now** always works; concurrent checks share one in-flight request. Checking fetches feed metadata only and shows up to date, a newer compatible version (with optional plain release notes), or a check error (a failed check never reads up to date; offer a Local Network permission hint only when relevant to an unreachable private feed). No update badge or nag appears outside Settings.

**Update now** downloads only the offered release, reports progress (bytes when known) without layout shift, verifies signature and identity, and discards partial or rejected packages. A verified release offers **Restart and update**; ordinary Quit (`Cmd-Q`, menu bar Quit) never applies it.

## Safe-to-quit gate, Metal shutdown, and recovery

Before handing off to Sparkle’s installer, atomically stop admitting new work across the UI, menu bar tray, and global shortcuts (`Engine::try_begin_update_install`) and check all active work:

- An active recording (`Phase::Recording`)
- A paused unfinalized session (`Phase::Paused`)
- In-flight transcription or local-AI post-processing (`Phase::Transcribing`, `pending > 0`, or `post_processing`)
- An in-flight speech-model download (`download.is_some()`)
- An in-flight recording-library audio encode (`Encode`) or title summary (`Summary`)
- An active speech-model load, unload, or switch

If any work is active, release the gate immediately, name the blocker in Settings, and let the user retry once clear. Flush pending settings and library writes; a flush failure releases the gate and keeps Scriber open. Never cancel jobs, discard recorded audio, or schedule a surprise restart. If macOS installation authorization is cancelled, release the gate so Scriber remains usable.

When Sparkle terminates Scriber to replace the bundle, `RunEvent::Exit` runs `Engine::shutdown()` so ggml’s Metal context is freed cleanly before AppKit exits (preventing `GGML_ASSERT` aborts), then Sparkle replaces the bundle and relaunches the original install path. Confirm the running build on next launch.

Failed download or verification leaves the running app intact; a failed swap preserves or restores the prior bundle (or reports the install path and recovery package); a successful swap with failed relaunch identifies it as a relaunch failure and offers manual reopen or reinstall. Rollback touches app executable files only and never modifies or downgrades user data under `~/Library/Application Support/com.jasonweddington.scriber/` (recording library, vocabulary, learned spellings, `settings.json`, or downloaded speech models).

## Delivery stages

1. **Packaging, signing, and publisher:** bundle pinned Sparkle 2, upgrade `scripts/sign-mac.sh` for inside-out nested signing and verification, build the fixture publisher and signed test apps/appcasts for both channels, and test Stable hotfix after Preview, stale or concurrent promotion, interrupted upload, tampered archive or feed, wrong team/channel/architecture, incompatible macOS, and host-to-host feed transition.
2. **Core and engine gate:** implement updater state/settings in `scriber-core` and the atomic safe-to-quit gate plus library `Encode`/`Summary` job tracking in `scriber-engine` (100% line coverage, zero surviving mutants).
3. **Native driver and Settings UI:** obtain approval on the Mac **Settings › Updates** UX mock, then wire the macOS Sparkle adapter (native daily checks, wake/foreground catch-up, custom `SPUUserDriver`) and Settings UI with unit, e2e, no-layout-shift, and axe checks covering disabled checks, foreground catch-up, error vs. up-to-date, explicit install, busy/dirty refusal, ordinary quit, interrupted download, failed swap, and failed relaunch.
4. **Pre-promotion rehearsal:** before any real promotion, rehearse the exact signed and notarized archive from a private candidate feed on a separate Mac account (including a normal user install in `/Applications`), verify served digest, nested signatures, and staple, confirm real speech model load, dictation, and clean Metal exit, and promote those identical bytes only under release authorization.
