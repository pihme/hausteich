---
type: Fact
title: The pond has two different 503s
description: "An empty 503 body is original_unavailable (no long-poll waiter); a JSON busy error is StorageError::Busy. The body tells them apart."
tags: [errors, http, fetch, sqlite]
generated: { by: agent/mcp, at: "2026-12-28T22:45:31Z" }
status: stable
---

Both are HTTP 503 with `Retry-After: 1`, and they mean different things. The response body tells them apart.

| body | source | meaning |
| --- | --- | --- |
| empty | `original_unavailable()` in `crates/hausteich-server/src/api.rs` | a fetch for an original found no long-polling Rinnsal: the source is offline, or the Rinnsal is between two long-polls |
| `{"error":"database is busy; retry later"}` | `StorageError::Busy` | SQLite reported busy for the whole retry budget (`BUSY_ATTEMPTS = 5`, `BUSY_TIMEOUT = 1 s`, `25 ms × attempt` backoff) |

A test assertion that prints `body: ` with nothing after it is the empty one. `tc_70_tc_75_get_original_reports_503_and_410_...` asserts the empty case deliberately; nothing asserts the busy case except the server unit test.

The empty-body 503 is issue #69: a second `get_original` issued while the Rinnsal is delivering the first lands in the gap in `Rinnsal::fetch_source_loop` (long-poll, then deliver). It shows up as flakiness in `incremental_sync::uidvalidity_change_between_syncs_rebuilds_the_folder_subtree_from_headers`, more often when the machine is loaded, and it turned `main` red once.

# Related Concepts
- [IMAP first-cut implementation](../history/2026-12-28-imap-implementation.md): The session that first misread these two and corrected it.
- [IMAP first-cut implementation](../history/2026-12-28-imap-implementation.md): The session first misread the two 503s and corrected the diagnosis.
- [Attachment path, pond item, Docling classification, and the long-poll waiter](../history/2026-12-28-imap-architecture-review.md): This session kept the empty 503 distinct and closed the waiter gap that produced it.
