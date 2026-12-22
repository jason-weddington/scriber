# Friction log

Times when building Scriber cost time or work it should not have. Each entry says what happened, what it cost, the evidence and the workaround.

## 2026-12-22: A decision linked to a roadmap item held up the build it wasn't about

- **What happened:** The lead asked for approval of the 0.23.0 release and linked the decision to the roadmap item. An open decision on a roadmap item blocks every task under it, so the spoken-language build waited for the answer, although only the release after it needed one. The lead reported it as waiting for a build slot without checking.
- **Cost:** About 1 hour 40 minutes, from 18:30 to 20:11 UTC.
- **Evidence:** `rollout_status` for `rol_01a29f04-6c3e-7475-b623-2606847d76d2` showed `reason: dependency`, "Waiting for Release Scriber 0.23.0 to GitHub once the spoken-language change lands?", for `tsk_01a29f04-4027-7698-baba-e6a462e3e6bb`.
- **Workaround:** Leave out `roadmapItemId` when a decision only affects what happens after the build, and check `rollout_status` before saying what a task is waiting for.

## 2026-12-22: A test that ran before a font loaded stopped the 0.23.0 release at the push

- **What happened:** `release.sh` passed every check, made the version commit and tag, then failed at `git push origin`, because the pre-push hook runs the full gate again and the release-notes test in `updates.spec.ts` failed. The test measured the Settings panel before its last font had loaded. The font made the speech model list 6 px shorter, the button moved, and Playwright scrolled the panel to follow it.
- **Cost:** About 35 minutes, and a second full gate run.
- **Evidence:** Repeated alone, the test failed 17 of 60 times. With the wait for fonts it passed 100 of 100.
- **Workaround:** `scrollToUpdates` now waits for fonts, which fixes the cause for every test that uses it. The tagged commit was pushed by hand with this fix on top, as AGENTS.md says to do when a release fails at the push.
