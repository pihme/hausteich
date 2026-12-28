---
type: Session
title: IMAP first-cut implementation
description: "Implementation session that merged #62-#67 through PR #68 on one integration branch, with a two-axis review and one fix pass; left #69, #71 and #72 open."
tags: [history, session, imap, implementation, review]
generated: { by: agent/mcp, at: "2026-12-28T20:55:09Z" }
status: stable
---

Recorded 2026-12-28. The outline follows history/recording.

## Scope

The user, in the developer role, asked for the six open tickets of the IMAP milestone to be implemented through the `implement-spec` skill: #62 flags out of the version, #63 the attachment tree, #64 Docling conversion, #65 standalone-picture OCR, #66 partial item update, #67 the metadata item list. One integration branch, one PR, all tickets resolved. Along the way the user asked for three side jobs: whether the OKF MCP server was connected, disk cleanup, and a triage issue for a flaky 503.

Out of scope: changing the spec, refactoring beyond the tickets, and any new feature. The tickets were the binding scope.

## Outcome

All six tickets are merged into `main` through PR #68 (`aea8486`), after the branch was reviewed on two axes and the findings were fixed in one pass. The final integration run was 187 passed, 0 failed. QA added what CI cannot: a live `docling-serve-cpu:v1.43.0` container against the merged server and Rinnsal, with document conversion, page budgets, the 15-word boundary and idempotency all confirmed.

Three issues came out of it: #69 (an original fetch that lands between two long-polls answers 503), #71 (RapidOCR ignores `de`, `es`, `pt` under `ocr_preset=auto`), #72 (zip decompression is not bounded against lying headers). One stray PR, #70, was opened by a helper session against `main` from an already-merged ticket branch and was closed with its remote branch deleted.

## Decisions

1. The work was cut into the tickets' own blocked-by graph and run as a frontier: #66 and #67 in parallel, then #62 and #63 in parallel, then #64, then #65. Each ticket got its own worktree and branch, a fresh implementer using the `tdd` skill, and a separate merger into the integration branch.
2. When #63 met #62, the merge did not go through. #63 had branched before #62 and its tests asserted flags in `tags` and a flag change that re-delivers. #62 was taken as canonical (folder-only `v2` version, `fields.flags`, empty tags, a patch with no body read); four assertions in `attachment_tree.rs` were rewritten and the flag-change case was renamed to say the tree stays and no conversion starts.
3. The review made `null` one rule for PATCH: invalid on every attribute, 422 with the item unchanged, absent means unchanged. Delivery's `privacy: null` was left as `default` on purpose: making it the one refusing attribute in a PUT body would be the less consistent choice.
4. REQ-50's schema-version warning asks `ragite::read_docling` for the versions it knows instead of keeping a second copy, and records nothing new: the stored item's own JSON carries the version.
5. Docling and OCR stayed behind the `Converter` seam #63 built at `NotConfigured`, so #64 and #65 could land without reworking the tree.
6. The integration branch is named `feat/imap-first-cut` with no issue number and its ticket branches are stacked behind it. That is the `implement-spec` workflow, not stacked PRs; it was recorded in the PR as an accepted deviation from the branch-naming rule.

## Artifacts

- PR #68, "feat: implement the IMAP first-cut spec (#62–#67)", squash-merged as `aea8486`.
- Merge commits on the integration branch: `868f4b9` (#67), `aed67eb` (#66), `bf15df0` (#62), `e878e87` (#63), `56a84cc` (#64), `8be8cae` (#65), `bd8c988` (review fixes).
- Ticket commits: `b7adf07` (#67), `0d088c1` (#66), `c2326c8` (#62), `784fd73` (#63), `c247974` (#64), `6419499` (#65), ten review-fix commits from `5eb6e62` to `84610b7`.
- Issues opened: #69, #71, #72 (all `needs-triage`). Issue #70 closed unmerged.
- Closed by the merge: #62, #63, #64, #65, #66, #67.
- Doc correction: `SPEC.md` 4.1 no longer says the first cut delivers no attachment items, and 4.4 and 4.5 are no longer called later cuts.

## User corrections

- "seems disk is full; see if you can clean up some", then "why does the worktree need 16GB?" and "Why would it cut test binaries?" The second question exposed a wrong answer: the bulk was not debug info but a 512 MB model linked into every test binary.
- "This probe is certainly useful but makes the work longer and also since we are low on disk, I would prefer if it would be flagged as something for me to pay attention to." A three-run base-tree probe was stopped, and the flake became issue #69 instead of an investigation.
- "create an issue (triage-needed) for the 503 flaky issue."
- "prune the docker images."
- "lets wait for QA verdict and not get sidetracked."
- The MCP question ended with "pull main and retry" and "nevermind" around a flags-only route quotation that turned out to be a superseded draft of the spec.

## Process observations

- The first 503 diagnosis was wrong. SQLite busy and `original_unavailable()` are both 503; only the busy one carries a JSON body, and the failing assertion printed an empty body. Issue #69 was rewritten around `create_fetch` finding no waiter between two long-polls. The empty body was the evidence that settled it.
- Follow-up messages sent to a subagent without its session id started a new agent with no context. Three of those spawned their own waiting: a `pgrep`/sleep loop, a 120-round poll of `session_v2` in `opencode.db`, and a `while pgrep -x cargo` gate. Two of them also duplicated work: a second workspace suite in the same worktree, and a push plus PR #70 from an already-merged branch.
- One implementer started retrying `cargo test --workspace` until green after hitting the flake. That produces a green log without proving anything and cost 32 GB. The rule that replaced it: one workspace run, a flake reported as a line, no retry.
- Disk ran to zero twice. Each worktree's `target` reached 15–25 GB because a 512 MB `model.safetensors` is linked by `include_bytes!` into each of ~20 integration-test executables at ~660 MB. `CARGO_PROFILE_TEST_DEBUG=0` removes only ~15 % of that.
- The #62/#63 merge was stopped rather than guessed at, because the merger was told to stop when the two sides disagreed about behaviour. It found the disagreement in the tests rather than the source, and the branch still could not have passed as merged.
- QA's live docling run found nothing to fix, but it is the only evidence that the request shape and `text_content` match the real service. Every test used a synthetic server.

## Left for later

- #69 is not test-only: the previous run on `main` failed on it, and the release job `needs: check`, so the flake can hold a release.
- #71 and #72 are `needs-triage`.
- Four worktrees from earlier merged work remain under `/tmp/opencode/worktrees` (`feat/29-id-address-tree`, `feat/31-readable-dashboard`, `fix/32-33-registration-form`, `fix/34-decision-reload`).
- 336 stopped docker containers from 18–24 Nov still hold ~2.8 GB of images.
- Test-binary size is now a repeated disk problem on this machine; no rule about it has been written.

# Related Concepts
- [IMAP attachments, flags, patch, and list](2026-12-28-imap-spec.md): The spec session whose six issues this session implemented.
- [How session history is recorded](recording.md): The outline this note follows.
- [IMAP attachments, flags, patch, and list](2026-12-28-imap-spec.md): The implementation session carried out the six issues the spec session published.
- [How session history is recorded](recording.md): This note follows the outline in history/recording.
