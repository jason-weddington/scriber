# Friction log

Times when building Scriber cost time or work it should not have. Each entry says what happened, what it cost, the evidence and the workaround.

## 2026-12-22: A decision linked to a roadmap item held up the build it wasn't about

- **What happened:** The lead asked for approval of the 0.23.0 release and linked the decision to the roadmap item. An open decision on a roadmap item blocks every task under it, so the spoken-language build waited for the answer, although only the release after it needed one. The lead reported it as waiting for a build slot without checking.
- **Cost:** About 1 hour 40 minutes, from 18:30 to 20:11 UTC.
- **Evidence:** `rollout_status` for `rol_01a29f04-6c3e-7475-b623-2606847d76d2` showed `reason: dependency`, "Waiting for Release Scriber 0.23.0 to GitHub once the spoken-language change lands?", for `tsk_01a29f04-4027-7698-baba-e6a462e3e6bb`.
- **Workaround:** Leave out `roadmapItemId` when a decision only affects what happens after the build, and check `rollout_status` before saying what a task is waiting for.
