---
type: Retro
title: Retro of the retro: what the environment cost the folder and paperless run
description: "Five environment observations from 30 sessions and the owner's decisions on them: no pre-commit fmt hook, the test loop in the agent prompt, a REQ index adopted, dispatch briefs and report standards owned by the driving agent."
tags: [retro, process, environment, subagents, decisions]
generated: { by: agent/mcp, at: "2026-12-30T00:50:00Z" }
status: stable
---

Recorded 2026-12-30 from the session in [history/2026-12-29-folder-and-paperless-implementation](../history/2026-12-29-folder-and-paperless-implementation.md), by reading `/root/.local/share/opencode/opencode.db` read-only and the repo's own `ci.yml` and `AGENTS.md`. The numbers are for the 30 sessions of that day: 2,900 shell commands, 60 `cargo fmt` runs, 66 `cargo clippy` runs, 378 single-test runs, 457 package runs, 43 workspace runs, 323 no-op commands, the two specs opened by tool 172 times.

The owner read the five candidates and decided each. The decisions are recorded here because they bind the next run; they are not open for a reviewer to reopen.

## Decisions

1. **No pre-commit format hook. Rejected.** Formatting does not belong to each commit. It is done once before a push and after a merge. The 60 manual runs are the agent's cost, not a reason for a guardrail; the run's shape is to format once at the merge. Filed as [Format once before a push and after a merge](../convention/format-at-the-merge.md).
2. **The cheap test loop belongs in the subagent prompt, not in `AGENTS.md`.** The driving agent writes each implementer's and merger's brief, and that is where `cargo check -p <crate>`, `cargo test -p <crate> --test <file>`, one workspace suite per merge wave and the `target/` cleanup belong. `AGENTS.md` keeps only the rule that must hold whoever the agent is: `cargo test --workspace` before `main`. Filed as [Iterate with one package or one test](../convention/iterate-with-one-package.md).
3. **A requirement index is adopted.** [SPEC-INDEX.md](../../SPEC-INDEX.md) at the repo root maps section to requirement range and names the two one-command reads, so a ticket that cites a REQ does not need the whole file. The owner asked for it; it is the only candidate that became a repo file.
4. **Dispatch briefs stay the driving agent's job.** They are written per call by the agent that runs the session, not turned into a skill or a repo document. A wrong brief is the driving agent's mistake to correct, and two of them were corrected in this session only after a round had been wasted. Filed with decision 5 as [The driving agent writes every dispatch brief and checks every report](../convention/subagent-briefs-and-reports.md).
5. **Report standards are the driving agent's job too.** What a subagent reports and how is set in its prompt, for each call: commits on the branch rather than modified files, the command and its real exit code, the test names a suite ran, what was dropped and why, and the head SHA. It is not a repo file; it is the driving agent's work, filed as [The driving agent writes every dispatch brief and checks every report](../convention/subagent-briefs-and-reports.md) so the next session starts from it.

## What the owner's decisions imply for the next run

- The driving agent reads the ticket before writing a brief and names the file each step touches; the two wasted rounds were a brief that contradicted its ticket and a rebuild that left a branch on an older commit.
- The driving agent checks an agent's claims against the branch and the log before relaying them; a green suite from a report is not a green suite.
- The driving agent writes the report shape into every brief, and the review brief carries the judgement calls no linter settles: a test that passes with the feature removed is not proof, and a refactor is green only when the workspace suite says so.

# Related Concepts
- [Folder and paperless Rinnsale for tickets #91 to #97](../history/2026-12-29-folder-and-paperless-implementation.md): The session these numbers and decisions come from.
- [Retro of the folder and paperless implementation](2026-12-29-folder-and-paperless-implementation.md): The same session's process candidates, from the agent's side.
- [A workspace build costs 15-25 GB](../convention/workspace-build-disk-cost.md): Why the test loop and the target cleanup matter.
