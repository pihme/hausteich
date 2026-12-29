---
type: Session
title: "Attachment path, pond item, Docling classification, and the long-poll waiter"
description: "Session that filed #74–#76 from an architecture review, implemented them with #69, #83 and #84 as separate pull requests, and merged all of those; #72 was left open."
tags: [history, session, imap, implementation]
generated: { by: agent/mcp, at: "2026-12-29T18:06:44Z" }
status: stable
---

Recorded 2026-12-28. The outline follows history/recording.

## Scope

The user asked to pull `main`, read the new knowledge-base notes and issue #69, and run an architecture review. The review named four candidates. The user then said to create issues first and work on all four in the developer role, and to solve #69 as well. Later the user added #83 and #84.

Out of scope: merging (QA merges), #72, persisting attachment places, and redesigning the address tree, the content cache, archive open, header reading, or the Docling converter. The empty 503 and the JSON busy 503 stayed two answers. The repeated token-rejected matches were left in one module.

## Outcome

All four candidates are on `main`. #69 was already filed; #74, #75 and #76 were filed before code. #83 and #84 were follow-ups filed by QA and then taken when the user named them. #71 was closed during the session by another pull request. #72 was not touched. The main checkout ended fast-forwarded at `52fffb0`.

## Decisions

1. The four candidates were separate pull requests, each branched from the current `origin/main`. No pull request was based on another open pull request.
2. #69 keeps one long-poll open across an original delivery. When that poll has already taken the next task, the task is queued and another long-poll is opened at once. Two idle polls were rejected: the broker's newest waiter wins and would steal the task.
3. #83 was extra commits on the #69 pull request, with `Closes #83`. A new branch from `main` would have copied the unmerged loop, and a branch from the #69 branch would have been a stack.
4. #74 records an attachment place in memory beside the address tree: root message, folder, UID, and the path of disambiguated part names. No attachment bytes and no flags. A fetch with a place walks that path. Archive open counts are task-local, entered inside the fetch loop.
5. #75 makes `pond_item` the only production place that sets the attachment role. After #76 merged, the Docling page budget is set inside `pond_item`.
6. #76 has one classification, `pagecount::recognize`. The wait is 30 seconds per page, at least 60 seconds, and at most 20 minutes. A legacy PowerPoint file is a document whose page count is unknown, so the wait stays at the ceiling.
7. #84 does not persist places. When this process has no recorded place, the fetch plans that mailbox message again and serves the part that is still there. A part that is not in the message is still gone. A fetch that already has a place still walks only that path.
8. Each bug fix started from a failing test at `get_original`: status and body bytes. The #83 red signal was that the source was online again after the second original had been accepted and was still unfinished. Sampling the offline gap, or `last_seen`, was not used: every online, offline, and touch update writes `last_seen`, and the gap is shorter than a reliable sample.
9. `ready-for-qa` was set only after CI succeeded on the current head. A later push cleared it, and the pull request went back to `ready-for-development` until the new head was green. There is no `in-progress` label.

## Artifacts

- Architecture report: `/tmp/architecture-review-20261228-221608.html`.
- Issues filed here: #74, #75, #76. Already open: #69. Taken after QA filed them: #83, #84.
- PR #82, "feat: fetch an attachment original by its recorded path (#74)", squash-merged as `8b3b187`.
- PR #80, "feat: classify a file once for the Docling wait (#76)", squash-merged as `fb3007b`.
- PR #79, "feat: build the pond item inside the attachment plan (#75)", squash-merged as `66c5e8c`. Head before merge: `afedece`.
- PR #85, "fix: serve an attachment original after a restart (#84)", squash-merged as `f0aef52`. Head before merge: `0706a10`.
- PR #78, "fix: keep a long-poll waiter across original delivery (#69, #83)", squash-merged as `52fffb0`. Heads: `dc7e08a` (the #83 commit), then `f599ec8` (merge of `main` through #82).
- Closed by those merges: #69, #74, #75, #76, #83, #84.
- Left open, and not this session: #72, with PR #86.

## User corrections

- "all four of them; create issues first, then work on them in the developer role. Also solve #69 while you are at it."
- "please also #83."
- The user sent the URL of issue #84, which added the restart follow-up to the same role.

## Process observations

- The first CI failure on PR #78 was the 10-second budget around the `--once` binary, which does not run the fetch loop. PR #77 had already replaced that wait with `wait_for_output_within`. The merge kept that helper.
- A test command whose shell was still in the main checkout compiled and ran the main tree. The command had to `cd` into the worktree.
- #79 conflicted twice. After #80, `ConversionRequest` required `budget_seconds` and the field was set inside `pond_item`. After #82, the conflict was the imports plus the new `path` field on two test `PlannedItem` values.
- The merge of `main` through #82 into PR #78 kept both the queued long-poll and the archive-count scope around that loop.
- `watch_ci_green.sh` printed `DONE` for a closed pull request on every pass. It does not remember a pull request it has already reported closed. That watcher was stopped and started again without the closed number.
- Worktrees lived under `/tmp`. Each was removed in the turn its pull request merged, and `main` was fast-forwarded in that same turn. Builds stayed one package at a time, with `CARGO_PROFILE_TEST_DEBUG=0` and `CARGO_PROFILE_DEV_DEBUG=0`. No `cargo test --workspace`.

## Left for later

- #72 is open. PR #86 tracks it. This session did not read or change it.
- Attachment places are still process memory. A restart plans the message again. Nothing persists the place.
- `/tmp/hausteich-okf` was still present at the end, marked prunable, and was left alone.

# Related Concepts
- [How session history is recorded](recording.md): This note follows the outline in history/recording.
- [IMAP first-cut implementation](2026-12-28-imap-implementation.md): This session closed #69, which that session left open, and continued the attachment work.
- [The pond has two different 503s](../convention/two-kinds-of-503.md): The empty 503 was the #69 and #83 failure. The JSON busy 503 was left alone.
- [in-progress is not a label here](../convention/labels.md): ready-for-qa was set only after CI on the current head. A push cleared it. There is no in-progress label.
- [A workspace build costs 15-25 GB](../convention/workspace-build-disk-cost.md): Package tests only, one at a time, with test debug info off. No workspace suite.
- [Retro of the IMAP architecture review](../retros/2026-12-28-imap-architecture-review.md): Retrospective candidates from this session. Not adopted.
- [Folder and paperless Rinnsale, content hash, and copies](2026-12-29-folder-and-paperless-spec.md): Session whose long-poll and archive byte-cap learnings were written into the shared Rinnsal rules.
