---
type: Fact
title: Iterate with one package or one test, gate the workspace once per wave
description: "cargo check -p, cargo test -p <crate> --test <file>, one workspace suite per merge wave. The loop belongs in each subagent's brief, not in AGENTS.md."
tags: [tests, cargo, subagents]
generated: { by: agent/cli, at: "2026-12-30T01:20:00Z" }
status: stable
---

The owner's decision, 2026-12-30: this test loop goes into the **brief of every subagent**, not into `AGENTS.md`. `AGENTS.md` keeps only the rule that must hold whoever runs: `cargo test --workspace` must pass before anything lands on `main`.

- `cargo check -p <crate>` to compile.
- `cargo test -p <crate> --test <file> <name>` for one test; one natural red, at most one mutation.
- `cargo test -p <crate>` for one package.
- `cargo test --workspace` once per merge wave, in the merger.

Why: every test binary links the 512 MB model ([A workspace build costs 15-25 GB](workspace-build-disk-cost.md)). On 2026-12-29, seven tickets spent 60 manual `cargo fmt` runs, 457 package suites and 43 workspace suites.

A refactor is green only when the workspace suite says so: a shared module's own binaries do not cover the error handling that stayed behind. #91 passed fmt, clippy and three fetch binaries, then failed the workspace suite on `tc_09`.
