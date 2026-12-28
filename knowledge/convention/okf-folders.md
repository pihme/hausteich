---
type: Fact
title: How a knowledge folder is added
description: "A new OKF folder is created by its first concept. The id index is reserved, the root index is not updated, and a markdown link does not clear an orphan."
tags: [okf, convention]
generated: { by: agent/mcp, at: "2026-12-28T17:26:51Z" }
status: stable
---

Learned while adding history/ and retros/ on 2026-12-28.

- A concept id that ends in `/index` is reserved. Create the first real concept inside the folder. That creates the folder and its index.
- Creating that concept updates the folder index. It does not add the folder to the bundle index at knowledge/index.md. Add that bullet by hand.
- A link in an index does not count as a relationship. okf_validate still lists the concept as an orphan until okf_relate connects it to another concept.
- convention/labels was already an orphan. validate then reports the bundle conformant and the gate failed. A new orphan is a new name on that list.

# Related Concepts
- [How session history is recorded](../history/recording.md): Filing a session folder follows these bundle rules.
