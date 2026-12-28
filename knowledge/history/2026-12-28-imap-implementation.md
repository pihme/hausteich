---
type: Session
title: IMAP first-cut implementation
description: "Implementation session that merged #62-#67 through PR #68 on one integration branch, with a two-axis review, one fix pass, and two disk failures caused by 660 MB test binaries; left #69, #71 and #72 open."
tags: [history, session, imap, implementation, review]
generated: { by: agent/mcp, at: "2026-12-28T22:45:26Z" }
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
### Disk

The machine started the session with 13 GB free (87 % used). It ran to zero bytes twice before the end and finished at 56 GB free. What happened, in the order it happened:

**What started it.** Every ticket worktree builds the whole workspace, and one build costs 15–25 GB. The reason is the test binaries: a test executable is ~660 MB, of which `.rodata` is ~532 MB (81 %) because the 512 MB `potion-multilingual-128M/model.safetensors` is baked into `ragite-models` with `include_bytes!` and copied into every executable that links it. The workspace has ~20 integration-test targets, so every worktree writes ~13 GB of binaries before clippy writes its own set beside them. The first clean numbers came from one binary: 655 MB total, 532.5 MB `.rodata`, 100.9 MB debug sections, 16.1 MB `.text`. Debug info is therefore 15 %, not the bulk; `CARGO_PROFILE_TEST_DEBUG=0` saves ~2.4 GB across a build, not the "tens of MB" claimed before the measurement.

The machine was already tight before this session: `/nix/store` 17 GB (several `rustc` builds at ~900 MB each, chromium 657 MB), Docker 11 GB of images (10.2 GB of it reclaimable), 9.6 GB of `target` in the main checkout, and about 4.7 GB of previous sessions’ scratch under `/tmp/opencode` (a 3 GB Docling Python venv, 1.1 GB scratch, review and download directories).

**What made it worse.**

- Two ticket worktrees building at once, which the frontier design encourages: two 25 GB targets, not one.
- Clippy and test keep separate artifact sets, so a worktree that ran both paid twice.
- Stale fingerprints were kept rather than replaced: `original_fetch` existed three times (2 GB), `hausteich_server` twice.
- The flake investigation: one implementer retried the workspace suite until green, five attempts, and a base-tree probe ran the suite three more times. That stretch consumed 32 GB.
- Stray sessions duplicated work: a second suite in the same worktree, and one with `CARGO_TARGET_DIR=/tmp/opencode/target-63`, which built another ~13 GB copy of the same tree.
- The first zero-byte moment came while one ticket finished its suite and another was still building; cargo does not stop at "low", only at "none".

**What helped, in order of effect.**

- Deleting a worktree `target` as soon as its branch was merged: 25 GB, 26 GB, 18 GB, 15 GB and 19 GB at different points. This was the single most effective habit; the checkout itself is ~1.5 MB.
- `cargo clean` in the main checkout, which no build was using: 10.1 GB.
- Purging previous sessions’ scratch and the Docling venv: ~4.5 GB, plus ~200 MB of pip cache and old installers.
- Removing the integration worktree once PR #68 merged: 19 GB.
- `CARGO_PROFILE_TEST_DEBUG=0` and deleting `target/debug/incremental` before a run: helpful, but a trim rather than a cure.
- The rule that one workspace run per ticket is the evidence: it removed the retry loops that were the largest single consumer during the bad stretch.
- `docker image prune -a` and `docker builder prune`: 6.094 GB + 2.113 GB, nine images left, all referenced by stopped containers from 18–24 Nov.

The healthiest state the session reached was after the work finished: targets deleted, the integration worktree removed, Docker pruned. Nothing about the test binaries changed, so the same pressure returns on the next workspace-heavy session.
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
- [Attachment path, pond item, Docling classification, and the long-poll waiter](2026-12-28-imap-architecture-review.md): The later session that closed #69 and carried the attachment candidates.
