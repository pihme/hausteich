---
type: Fact
title: Format once before a push and after a merge, not per commit
description: "pihme/hausteich: no pre-commit hook and no per-commit fmt; the merger formats once before a push and after a merge. Owner decision 2026-12-30."
tags: [formatting, commits, rust]
generated: { by: agent/cli, at: "2026-12-30T01:20:00Z" }
status: stable
---

The owner's decision, 2026-12-30, after a proposal for a pre-commit hook was rejected: a repository is not formatted commit by commit. Formatting happens **once before a push and after a merge**.

- No `.githooks`, no `core.hooksPath`, no pre-commit hook is installed for this.
- The merger runs `cargo fmt --all -- --check`; when it is red, `cargo fmt --all` goes in as its own Conventional Commit.
- CI's format check stays; it reports the same thing one step later.
- A merge commit is never amended to absorb a formatting change. On 2026-12-29 that produced a duplicate merge commit in pihme/hausteich.
