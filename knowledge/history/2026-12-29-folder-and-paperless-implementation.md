---
type: Session
title: "Folder and paperless Rinnsale on one integration branch, and the review that found them fat and faulty"
description: "Developer session for tickets #91 to #97 on PR 99: the ticket graph, three #91 rounds, the lost /tmp/opencode, a two-axis review that found three spec defects and about 1.7k removable lines, and the process misses that made it slow."
tags: [history, session, folders, paperless, implementation, review, incident]
generated: { by: agent/mcp, at: "2026-12-30T00:05:00Z" }
status: draft
---

Recorded 2026-12-30 for the session that began 2026-12-29. The outline follows history/recording.

## Scope

The user asked to pull `main` and run `/implement` in the Developer role for tickets #91 to #97 (the folder and paperless Rinnsale, the content hash, the copies read, and sharing the Docling client, archive opener and fetch long-poll). Part-way through, the user changed the method to `/implement-spec`: the whole spec on one integration branch, one worktree per ticket, a merger between each ticket and the branch. PR 98, opened for #92 under the first method, was closed unmerged. Merging and labels stay with QA. Near the end the user asked for a thorough two-axis review, specifically including a challenge of the line count.

## Outcome

Draft PR 99, `feat/integration-folder-paperless` to `main`. Commits on it at the last verified point `08b09cd`, pushed, 311 workspace tests green, all seven tickets ticked in the PR body.

| ticket | what it added | how it landed |
| --- | --- | --- |
| #92 | `content_hash` on the item, list and search hit, patched on the next body read | merged as `7c0cbf8` |
| #93 | `GET …/items/{id}/copies`, open read, plus a `hausteich-server: storage error:` line and its test | merged as `b760e3a` |
| #91 | the `hausteich-rinnsal` crate and the fetch long-poll in it, token refusals restored | three rounds; merged as `b61db08` |
| #94 | the folder Rinnsal | merged as `3771fea` |
| #97 | the paperless-ngx Rinnsal, and a list that verifies a presented source token | merged as `eb77ec3`; the list fix as `4166d06` |
| #95, #96 | folder archives; config-narrowing deletion | merged as `08b09cd` |

At the end of the recorded session, two branches existed off `08b09cd` and were not yet merged: `fix/review-findings` (three defects from the review; the agent had not reported) and `refactor/line-cuts` (six commits, about 500 lines cut, two suites running).

## Decisions

1. The ticket graph is #91 and #92 with no blockers; #94 and #97 on both; #93 on #92; #95 and #96 on #94. The PR is one integration branch; each ticket gets a worktree whose branch starts from the integration tip, merges the tip back before reporting, and a merger folds it in without squashing. No stacked PRs.
2. #91 was fixed rather than narrowed after the Owner chose "fix #91: move the loop", because #97 already names the shared long-poll. Round two's move was right; round three restored `SourceTokenRejected` at all six sites `b760e3a` had, once the workspace suite caught its deletion.
3. #93's single workspace run failed three `concurrency.rs` tests with 500 at a first PUT. A diagnosis forced a panic in `get_copies` and the suite still passed, and it never reproduced in either tree, so #93 is not the cause. The cause is still unknown; #93 added the `storage error:` line and a test that forces a `StorageError::Sqlite` through the 500 path.
4. The busy-database 503 on `/original` is reachable with a concurrent writer, not a #91 defect.
5. The item list verified no token at all: an unknown token and another source's token both listed. The Owner chose to fix it inside the paperless work rather than file it. Absent token stays `200` (REQ-67 and REQ-86 say reads are open); an unknown token is now `401`, another source's `403`; the rule is one new sentence in REQ-67 and TC-24. All three Rinnsale list with the stored token.
6. The dot-component rule and the skip suffixes do not conflict: the probe showed `server.pem` is skipped by its suffix. #94's dangling-symlink test proves the walk skips a dangling link, not REQ-45's unreadable file; that half of TC-45 has no test.
7. #96's "a lowered size cap deletes nothing" is a real defect found by the review, not by a test: `is_under_rules` compares against the current cap, so an item delivered under a wide cap survives a narrowed one. The fix compares against the stored `fields.size`.
8. A directory reached by two sibling symlinks is walked twice, because the walk guards with the ancestor chain only. REQ-42 says a cycle is walked once; the fix is a visited `(dev, ino)` set.
9. `content_hash` is stored as given, so an upper-case `original_checksum` from paperless breaks the copies read. The fix lower-cases it in the paperless mapping and rejects a non-64-lowercase-hex value on the server.

## The review

Two axes ran against the pushed `08b09cd`, each with the Owner's suspicion pasted in full: challenge the line count and find consolidation.

- **Spec axis.** No requirement missing outright; three defects as above; the root `rinnsal-paperless.example.json` duplicates the crate's example and neither is loaded from code; REQ-42's rules exist in three places in the folder crate. It verified one claim by execution: disabling the unchanged-archive short-circuit left the folder suite green, so nothing pins it.
- **Standards and lines axis.** Product lines added 5,001, tests 6,003. Removable with one abstraction each: state file ~190 (two copies identical), shared config part ~150, CLI base ~45, `fetch_failure`/`token_rejected` ~40, REQ-42 rules ~40. Removable from tests: a 110-line `AnsweringServer` used by one test (−90), a 150-line Rust-literal tokenizer proving nothing behavioural (−150), a duplicate missing-key test pair (−45), a shared state roundtrip (−40), 82 near-identical harness lines (−80), a `RinnsalConfig` literal repeated 13 times (−120). `tc_43_a_move_deletes_the_old_id` passes with `delete_item` stubbed out. Largest single removable block: `folder/tests/start_and_tokens.rs:330-439`.

## Process misses

1. **Two modes for one job.** `/implement` then `/implement-spec`, PR 98 closed, a branch left on origin.
2. **A recursive rm of the wrong path** by an agent: `/tmp/opencode` deleted where a `target/` was meant. Commits survived in git; trees and notes did not.
3. **Three rounds for #91** because the first brief left the long-poll in the IMAP crate while the ticket said otherwise.
4. **Two agents created with a literal "x"**, one of them doing real work under the title "noop".
5. **A branch moved backwards** by the coordinator when re-creating a worktree, leaving `218e046` (the stale-member fix) with no ref; only the merger's stop caught it.
6. **The review was started against a tree the merger was still changing**, and a "step 2" repeated the merger's own suite.
7. **A fix-pass agent uncommitted for its whole run and padded its log with no-ops**, with `cd` into a misspelt root swallowed by `2>/dev/null`.
8. **A 90-minute budget read as spent after nine minutes**, because the brief gave a number the agent could check but not measure.
9. **Volume over judgement.** 529 test commands, 95 workspace runs and 447 edits across 18 subagents; more than half the hand-over time went into mutation probes and a workspace suite per ticket, which the review then found had missed three defects a read would have caught.

## Artifacts

- PR 99, draft; PR 98 closed unmerged. Branches `feat/92-content-hash` (closed PR's) still on origin.
- Integration branch `feat/integration-folder-paperless`, last verified pushed head `08b09cd`; after it, `fix/review-findings` and `refactor/line-cuts` off that base.
- `/work/INCIDENT-2026-12-29-opencode-deleted.md`.
- Candidate: knowledge note [A recursive removal needs a path verified in the same command](../convention/rm-rf-needs-a-verified-path.md).

# Related Concepts
- [Folder and paperless Rinnsale, content hash, and copies](2026-12-29-folder-and-paperless-spec.md): Spec session that published #91 to #97.
- [Retro of the folder and paperless implementation](../retros/2026-12-29-folder-and-paperless-implementation.md): Candidates from this session, not adopted.
- [How session history is recorded](recording.md): Outline this note follows.
