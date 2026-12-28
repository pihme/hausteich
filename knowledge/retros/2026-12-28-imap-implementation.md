---
type: Retro
title: Retro of the IMAP first-cut implementation
description: "Unadopted process candidates from the 2026-12-28 implementation session: subagent session ids, disk budgets, retry-until-green, the in-progress label, CI cost per push, and the replaced watcher prompt."
tags: [retro, process, imap, disk, subagents]
generated: { by: agent/mcp, at: "2026-12-28T22:51:10Z" }
status: draft
---

Recorded 2026-12-28 from history/2026-12-28-imap-implementation. These are candidates. None of them is adopted, and none of them is implemented.

The expensive misses were coordination and disk, not the code: every defect the review found was caught before merge. Seven CI runs, one of them red on the flake, and two runs to zero bytes free.

## Candidates

1. **A subagent correction needs its session id.** Follow-ups sent without `sessionID` started three contextless agents that invented waiting: a `pgrep`/sleep gate, a 120-round poll of `session_v2` in `opencode.db`, and a loop over `cargo`. Two of them duplicated work: one rebuilt the same tree into `/tmp/opencode/target-63` (about 13 GB), the other pushed an already-merged branch and opened PR #70. Edit: in the global `AGENTS.md` parallel section, "A follow-up to a running subagent passes its `sessionID`. A new subagent is for new work only; one with no task stops."
2. **Disk has no rule and no guardrail.** Zero bytes free twice. A workspace build is 15–25 GB because the 512 MB model is linked into each of ~20 test binaries (~660 MB each, `.rodata` 532 MB of it). What helped was a habit, not a rule: delete a worktree `target` when its branch merges (25, 26, 18, 15 and 19 GB at different points). Edit: repo `AGENTS.md` under Tests — build with `CARGO_PROFILE_TEST_DEBUG=0`, delete a merged worktree `target`, one workspace suite per change.
3. **Retry-until-green hides failures.** One implementer looped the workspace suite five times until it went green; separately, one of seven CI runs on the integration branch failed on the #69 flake and a later push buried it. Edit: global `AGENTS.md` verify section, "One run is the evidence. A failing test is reported once with its name and error line; a green retry is not evidence."
4. **`in-progress` cannot succeed.** `docs/agents/team.md` lines 50 and 57 say to set it, the repo defines 0 labels by that name, and agents must not create labels, so `gh issue edit --add-label in-progress` failed six times in one step. Edit: delete the row and the bullet from `team.md` (presets first), since this repo deliberately lacks the label; `convention/labels` already records why.
5. **A draft PR costs one CI run per merge push, and nothing watches them.** Seven runs at ~30 minutes each; the red one sat unnoticed until the branch was finished. Edit: in `implement-spec`, start the monitor when the draft PR opens and keep pushing to the same head, instead of starting the monitor when the branch is done.
6. **The global `AGENTS.md` carries a watcher prompt that the plugin replaced.** About 40 always-loaded lines plus a QA-channel recipe, both written before PR Monitor existed; the plugin already reads the three channels and owns readiness. Edit: state "use the PR Monitor plugin" and delete the prompt, its rules list and the three `gh api` calls.
7. **`pub` hides dead code from the only check the repo runs.** `pagecount::budget` shipped with no caller and clippy `-D warnings` did not flag it, because `dead_code` skips public items; the review found it by reading. Edit: `#![warn(unreachable_pub)]` in the Rinnsal crate so CI turns an unused public helper red.

## Left as it is

- Navigation worked: the read-only exploration pass left `path:line` notes that implementers used instead of re-searching. Keep the practice; no rule needed.
- The #62/#63 semantic conflict was caught because the merger was told to stop when the two sides disagreed about behaviour. That instruction already earns its place.
- No `CODING_STANDARDS.md`. Six judgement findings from the review (error-field clumping, four item-field mappings, the `401 | 403` cascade, role as a bare string) were consciously deferred; a standards file for them would spend review attention without a defect behind it. Candidate 7 covers the one that did produce dead code.

# Related Concepts
- [IMAP first-cut implementation](../history/2026-12-28-imap-implementation.md): The session these candidates come from.
- [Retro of the IMAP spec session](2026-12-28-imap-spec.md): The earlier retro from the same day.
- [IMAP first-cut implementation](../history/2026-12-28-imap-implementation.md): The retro candidates come from the implementation session it links to.
- [Retro of the IMAP architecture review](2026-12-28-imap-architecture-review.md): The later retro. It does not repeat the disk or in-progress candidates.
