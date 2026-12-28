---
type: Fact
title: in-progress is not a label here
description: "pihme/hausteich does not define the in-progress label, and missing labels are not created."
generated: { by: agent/mcp, at: "2026-12-28T22:45:34Z" }
status: stable
---

docs/agents/team.md tells the working role to set in-progress and remove it at the next handover. gh label list on pihme/hausteich has no in-progress label. Do not create it. ragite and ragite-demo already define that label.

# Related Concepts
- [IMAP first-cut implementation](../history/2026-12-28-imap-implementation.md): This session tried to set the in-progress label on six issues and failed, confirming the fact.
- [Attachment path, pond item, Docling classification, and the long-poll waiter](../history/2026-12-28-imap-architecture-review.md): This session set ready-for-qa only after CI on the current head, and a push cleared that label.
