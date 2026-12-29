---
type: Retro
title: Retro of the folder and paperless spec session
description: "Unadopted environment changes from the 2026-12-29 spec session, ordered by severity."
tags: [retro, process, spec]
generated: { by: agent/mcp, at: "2026-12-29T18:10:58Z" }
status: draft
---

Recorded 2026-12-29 from the session in history/2026-12-29-folder-and-paperless-spec. These are candidates. None of them is adopted, and none of them is implemented.

The expensive miss is a first-cut case that now requires behavior the test spec still places outside that suite. CI runs cargo fmt, clippy, and cargo test. No Rust changed, so those checks stayed green.

## Candidates

1. A first-cut case does not gain behavior the suite header still excludes. Removing the words "later cut" left the exclusion list in the test-spec header: REQ-120 and REQ-122 through REQ-127 stay outside the first-cut acceptance. In the same edit, TC-65, TC-67, and TC-119, whose requirements stay inside the suite, were rewritten so a search hit includes the content hash, the copies read is an open read, and a content-hash patch leaves the chunks unchanged. TC-119 is already implemented. The next pass that aligns the first-cut tests with those sentences will build #92 and #93 inside the suite those tickets sit outside. Add one sentence to the spec-editing note the agent reads at the start of a spec session: new behavior goes on its own requirement and case; a case whose requirement stays in the first-cut suite does not gain behavior the header still excludes. This is a review judgement. A word-search for "content hash" would be a one-off, not a linter.

2. `/to-spec` publishes one issue. `/to-tickets` slices it. The user said the question about one issue versus several was their error. The live `/to-spec` skill already says one spec. The 2026-12-28 spec retro, candidate 2, still says to publish every decision and does not say whether that is one issue or many. This session cited that line. Rewrite that candidate, and add one sentence to the `/to-spec` skill: the command publishes one issue; every decision from the conversation that does not already have an issue goes in that issue; splitting into blocker-linked tickets is `/to-tickets`. Do not treat the user's question as an agent miss.

## Left as it is

- AGENTS.md length. The earlier spec retro left it. This session did not trip on it.
- The Rust CI checks. They are the right guardrail for code. They do not read the spec.
- Repo milestones were the link target. The token cannot list GitHub Projects (`read:project` is missing). Nothing in the request showed a Project board was meant.
- The blocked-by recipe still sits under Wayfinder. That is already candidate 6 of the 2026-12-28 spec retro. This session used the integer issue id, and the links stuck.
- The seam pause in `/to-spec` is already candidate 5 of that retro. #90 stated the seam and was deleted before the user commented on it.

# Related Concepts
- [Folder and paperless Rinnsale, content hash, and copies](../history/2026-12-29-folder-and-paperless-spec.md): Retro of this session. The candidates are not adopted.
- [Retro of the IMAP spec session](2026-12-28-imap-spec.md): Earlier spec retro. Its candidate 2 is the ambiguous publish-the-rest line this retro asks to rewrite.
