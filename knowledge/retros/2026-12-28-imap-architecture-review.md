---
type: Retro
title: Retro of the IMAP architecture review
description: "Unadopted candidates from the architecture-review session: the CI watcher repeats DONE, builds inherit the main checkout, attachment tests retry the empty 503, and a push can clear every ready-for label."
tags: [retro, process, imap, ci]
generated: { by: agent/mcp, at: "2026-12-28T22:51:08Z" }
status: draft
---

Recorded 2026-12-28 from history/2026-12-28-imap-architecture-review. These are candidates. None of them is adopted, and none of them is implemented.

The code defects were caught by a red test or by CI before merge. The expensive misses were the watcher, the shell's working directory, and a test helper that treats the empty 503 as a retry.

## Candidates

1. **A closed pull request makes `watch_ci_green.sh` repeat `DONE`.** At lines 58–62 the script prints `DONE`, deletes that PR's line from the state file, and loops. Thirty seconds later the PR is still closed, the state line is gone, and it prints `DONE` again. This session killed the watcher twice for that spam (closed #80, then #79). Killing it is how a later green is missed. Edit: in `~/.grok/long-running-background-tasks/watch_ci_green.sh`, record `$num $sha CLOSED` and print `DONE` only when that marker is new. When every listed PR is closed, exit 0.
2. **A build command inherits the main checkout.** `docs/agents/team.md` says to use a worktree and never says that the shell starts in the main checkout. Two `cargo test` launches for #69 ran in `/home/peter/github/pihme/hausteich` and were killed (`38065c1e`, `baf40d5f`) before they compiled the new test. Edit: in the worktree paragraph of `team.md`, presets first: "The shell starts in the main checkout. A command that builds or tests begins with `cd` into the worktree."
3. **`attachment_tree`'s `original()` retries every 503 for five seconds.** The comment calls that the documented unavailable answer. It is also the #69 and #83 failure. A regression that recovers inside five seconds stays green in that file. The tests that fail it live only in `original_fetch.rs`. Edit: wait until the source is online, then send one `get_original`. A 503 is the result.
4. **A push can leave a PR with no ready-for label.** `team.md` says a push removes `ready-for-qa` and the PR keeps `ready-for-development`. After `f599ec8` landed on #78, `gh pr view` showed `labels: []` while CI was still running. No workflow in `.github/` puts a label back. Edit: in the same push sentence, presets first: when the push removes the only ready-for label, set `ready-for-development` in that step.

## Left as it is

- The disk rule and the `in-progress` row are already candidates in the implementation retro, and they are still unadopted. This session followed the knowledge notes instead: one package test, debug info off, no `in-progress` label. It did not run out of disk and it did not call `gh issue edit --add-label in-progress`.
- CI already runs `cargo fmt`, `clippy -- -D warnings`, and the tests. The missing `budget_seconds` field and the missing `PlannedItem.path` failed the compiler.
- The rename of this session's history note was a hand edit of the inbound links. `okf_validate` then reported no broken links and no orphans. A rename tool would save a turn. It is not a defect.
- `AGENTS.md` did not cause a mistake this session. Leave it.

# Related Concepts
- [Attachment path, pond item, Docling classification, and the long-poll waiter](../history/2026-12-28-imap-architecture-review.md): Retro of this session. The candidates are not adopted.
- [Retro of the IMAP first-cut implementation](2026-12-28-imap-implementation.md): The earlier retro from the same day. Its disk and in-progress candidates are still unadopted.
