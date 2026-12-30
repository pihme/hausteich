---
type: Retro
title: Retro of the retro: what the environment cost the folder and paperless run
description: "Five environment candidates measured from 30 sessions: no pre-commit guardrail, no cheap test mode in the pointer set, no REQ index, hand-built subagent briefs, and no verifiable green. Each with its number."
tags: [retro, process, environment, subagents, guardrail]
generated: { by: agent/mcp, at: "2026-12-30T00:40:00Z" }
status: draft
---

Recorded 2026-12-30 from the session in [history/2026-12-29-folder-and-paperless-implementation](../history/2026-12-29-folder-and-paperless-implementation.md), by reading `/root/.local/share/opencode/opencode.db` read-only and the repo's own `ci.yml` and `AGENTS.md`. Candidates only; none is adopted.

The numbers are for the 30 sessions of that day: 2,900 shell commands, 60 `cargo fmt` runs, 66 `cargo clippy` runs, 378 single-test runs, 457 package runs, 43 workspace runs, 323 no-op commands, 24 of 30 sessions running `cargo fetch --locked`.

## Candidates, by severity

1. **A pre-commit guardrail for fmt, because the cheap check was run by hand 60 times.** The repo has no `.git/hooks` hook and no `core.hooksPath`, so `cargo fmt` ran in a 15–25 GB worktree 60 times and two pushes still failed the format check, one of them amended onto a merge and producing a duplicate merge commit. CI's "Format check" step exists and catches it only after a push. Cheap fix: a pre-commit hook running `cargo fmt --all -- --check` on staged `.rs` files; fmt needs no model download.

2. **The iterate command is not in the pointer set.** `AGENTS.md:17` names `cargo test --workspace` for landing and `-p hausteich-acceptance` for the assembled suite, and nothing names the cheap loop. The cost: 378 single-test and 457 package runs, 95 workspace runs. Navigation pointer, one line beside the Tests bullet: `cargo check -p <crate>` to compile, `cargo test -p <crate> --test <file>` to iterate, one workspace suite per merge wave. The disk cost is in [A workspace build costs 15-25 GB](../convention/workspace-build-disk-cost.md).

3. **No REQ index, so the specs were read whole and often.** `SPEC-formal.md` (398 lines) and `TESTSPEC.md` (529) were opened by tool 172 times across the sessions; a ticket names a REQ and the agent has to find it. Fix: a five-line index at the top of `SPEC-formal.md` (topic → REQ range: 41–49 folders, 50–58 Docling and pictures, 120–127 hash, copies and folder rules) and one `AGENTS.md` line naming the index as the entry point for a ticket that cites a REQ.

4. **Subagent dispatch briefs were built by hand, and two were wrong in the shape the repo cares about.** Nine brief files; the #91 brief left the long-poll in the IMAP crate while the ticket said otherwise (three rounds), and a rebuilt worktree checked out at an older commit, moving `feat/95-folder-archive` off its accepted fix. What to build belongs to the ticket; how this repo builds (worktree from the integration tip, merge the tip back before reporting, commit as you go, one package test, no mutation probes) belongs in one skill so it has one source of truth.

5. **A green suite is believed less than a red one, so a report has no artifact.** One merger's verdict rested on a summary over 29 binaries without names; one implementer's green suite held a test that passed with the feature removed. A `scripts/verify.sh <package>` writing `verification.json` (command, exit code, totals per binary, head SHA) would make "green" a file; it is last because it costs build time.

## Judgement calls, for review, not for a linter

- A test that passes with the feature removed is not proof.
- A report names a command whose exit code can be found in the tree or the log.
- A refactor is green only when the workspace suite says so: a shared module's own binaries do not cover the error handling that stayed behind. #91 passed fmt, clippy and three fetch binaries, then failed the workspace suite on `tc_09`.

None of these is mechanical; the review is the right owner. `AGENTS.md` (77 lines) and `docs/agents/team.md` (191) are not too large and caused no missed finding.

# Related Concepts
- [Folder and paperless Rinnsale for tickets #91 to #97](../history/2026-12-29-folder-and-paperless-implementation.md): The session these numbers come from.
- [Retro of the folder and paperless implementation](2026-12-29-folder-and-paperless-implementation.md): The same session's process candidates, from the agent's side.
- [A workspace build costs 15-25 GB](../convention/workspace-build-disk-cost.md): The cost candidates 1 and 2 spend.
