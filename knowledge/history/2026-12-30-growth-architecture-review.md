---
type: Session
title: "Pond verbs, content hash, and the copied test harnesses"
description: "Architecture review of the growth in 5bab073. Five candidates became #106–#111. No product code changed."
tags: [history, session, architecture, review]
generated: { by: agent/mcp, at: "2026-12-30T08:22:20Z" }
status: stable
---

Recorded 2026-12-30. The outline follows history/recording.

## Scope

The user asked for an architecture review, and to read the knowledge base and the latest retros, because the codebase had grown. The review read the commits since the IMAP architecture review, the folder and paperless implementation record, and the second reading of that run.

Out of scope: changing SPEC.md, STACK.md, or RAGITE.md; implementing a candidate; grilling one candidate; merging.

## Outcome

The report is `/tmp/architecture-review-20261230-091029.html`. It names five candidates. The user said to ticket all of them. Six issues are open: #106, #107, #108, #109, #110 and #111. #110 is blocked by #109. No product code changed.

On the tree at `5bab073`, Rust under `crates/` was 22,238 product lines and 24,044 test lines. That commit is the growth the review measured, in insertions under `crates/`: folder 5,520, paperless 3,429, the IMAP crate 1,238, pond storage 1,198, the shared Rinnsal library 558, acceptance 508.

## Decisions

1. The walks stay. The folder walk, the paperless walk and the mailbox walk are the depth that `5bab073` bought. ADR-0003 keeps the address tree in the Rinnsal. The fetch long-poll stays in the shared library, with its three deliverers.
2. A shared state file, config loader, CLI and one `RinnsalError` stay off. The second reading had already left that cut off #99. The source key differs (mailbox, root, paperless), the config checks differ in order, and paperless stringifies a loop failure where the other two downcast it. A shared parser of the common flags would only take the next argument.
3. The four pond verbs get one classification. Put accepts 200 or 201, patch accepts 200, delete accepts 204, and list accepts 200. 401 or 403 on any of them is the source-token refusal. Any other status is that verb's rejection. The list path matches a client error today; the other verbs match an HTTP status. Paperless has no patch arm and does not gain one. Registration and the stored source stay in each Rinnsal. This is #106.
4. One recognizer decides that a content hash is 64 hex characters, compared in lowercase. The paperless Rinnsal uses it when delivering and when deciding a stored item is current. The copies read uses it too, so the same digest matches ignoring letter case, and a value that is not 64 hex characters stays stored and is not a copies key. The pond does not refuse that value on intake: the spec stores a content hash, and the storage tests keep `abcd`. A message version and a certificate fingerprint stay out. This is #107, the checksum defect the second reading kept.
5. One mailbox mock, the richer of the two, serves the IMAP tests and the acceptance suite. It lives in a crate that neither the pond nor a Rinnsal depends on, because the acceptance crate already depends on the IMAP crate. The paperless stand-in, the Docling stand-in and the folder fixture stay. This is #108.
6. A test-only module starts the pond and reads the dashboard markers for online and for the last item change. The acceptance library does not depend on the server. This is #109. #110 moves the folder, paperless, IMAP, acceptance, MCP and server harnesses onto it, and replaces the tests that open the database to read whether a source is online. Mapping an approved source onto a stored source stays in the test that knows the mailbox, the root or the archive.
7. The state-file write is the speculative candidate, and the user included it with the others. One write: a missing file is no state, the directory and the file are owner-only, and the write renames a temporary file into place. The stored record stays in each Rinnsal. The copies have not drifted. The gain is the mode bits. This is #111.
8. #110 is blocked by #109. The other five can start at once. #106 and #107 both edit the paperless sync. #108 and #110 both edit the IMAP test harness. Those overlaps are not blocking edges.

## Artifacts

- Report: `/tmp/architecture-review-20261230-091029.html`.
- #106, classify pond list, deliver, patch and delete in one module.
- #107, recognize a content hash once for delivery and the copies read.
- #108, share one mailbox mock between the IMAP tests and the acceptance suite.
- #109, add a test pond that starts Hausteich and reads the dashboard.
- #110, move the test harnesses onto the test pond. Blocked by #109.
- #111, save a Rinnsal state file with one owner-only write.
- Each issue carries `enhancement` and `ready-for-development`.

## User corrections

- After the report asked which candidate to explore, the user said "all of them" and named the tickets command.
- The proposed list was six tickets, because the test pond splits into the crate and the harness move. The user said the granularity feels right.

## Process observations

- The second reading and the implementation record were read before the scan. That is what kept the unkept line-cut of a shared state file, config and CLI from being filed again.
- The first sketch of a pond-session module included registration, the state file and the error type. A walk of the three Rinnsale showed those fail the deletion test: the source key is filled at the call site, and the three verb implementations have already drifted. The filed ticket is only the classification.
- The ticket list was shown before any issue was created. The user approved it in one reply. The blocking edge was set with GitHub's issue dependency, and a query confirmed #110 is blocked by #109.

## Left for later

- #106 through #111 are open. None of them is implemented.
- #106 and #107 will conflict if they run together, and so will #108 and #110. The tickets do not block each other for that.
- The report file is in the temp directory. It is not in the repo.

# Related Concepts
- [How session history is recorded](recording.md): Outline this note follows.
- [Second reading of the folder and paperless implementation](2026-12-30-implementation-second-opinion.md): The reading this review checked before scanning. It kept the checksum defect and left the shared types off.
