---
type: Fact
title: in-progress is not a label here
description: "pihme/hausteich does not define the in-progress label, and missing labels are not created."
generated: { by: agent/mcp, at: "2026-12-28T21:07:59Z" }
status: stable
---

docs/agents/team.md tells the working role to set in-progress and remove it at the next handover. gh label list on pihme/hausteich has no in-progress label. Do not create it. ragite and ragite-demo already define that label.

# Related Concepts
- [IMAP first-cut implementation](../history/2026-12-28-imap-implementation.md): This session tried to set the in-progress label on six issues and failed, confirming the fact.
