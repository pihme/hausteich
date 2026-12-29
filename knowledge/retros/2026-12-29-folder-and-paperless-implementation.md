---
type: Retro
title: Retro of the folder and paperless implementation
description: "Candidates from the Developer session on PR 99: a recursive rm of the wrong path, a refactor that deleted an error variant, and a flake filed by name."
tags: [retro, process, implementation, incident]
generated: { by: agent/mcp, at: "2026-12-29T20:40:00Z" }
status: draft
---

Recorded 2026-12-29 from history/2026-12-29-folder-and-paperless-implementation. Candidates only; none is adopted.

The expensive miss was the incident: a fix agent deleted `/tmp/opencode` where it meant to delete one `target/`. The commits survived in git; the trees, the briefs and another session's scratch did not. The next most expensive was a refactor that passed fmt, clippy and three test binaries while deleting a variant a workspace test proves.

## Candidates

1. **A recursive removal takes a literal path tested in the same command.** Global `AGENTS.md`, environment section: "Never `rm -rf` a variable, a glob or a path that was not `ls`-ed in the same command; to clear a build, `cd <worktree> && pwd && du -sh target && rm -rf ./target`." The failing call used the wrong directory, not a wrong variable, so the rule names the shape that works: change into the directory, then remove a relative name.

2. **A move is not green until the workspace suite says so.** The #91 fix ran fmt, clippy and three fetch-heavy binaries and reported green; the workspace suite then failed on `tc_09`. Move code changes belong with one workspace run before the report, not after the merge. This is the "one run is the evidence" rule pointed at refactors: a shared module's test binaries do not cover the error handling that stayed behind.

3. **A flake without a cause is named, not filed.** #93's three 500s at a first PUT were reported honestly, diagnosed to be caused by #93 (unreachable code) and not reproduced in either tree. The useful outcome was the log line and a test that forces a storage error through the 500 path, not an issue with no cause. File the issue on the second sighting.

## Left as it is

- The stacked-branch rule in `docs/agents/team.md` does not fit `/implement-spec`, which is one integration branch by design. The user chose the method; the two rules coexist until someone reconciles the wording.
- The merger briefs this session wrote forbade `git reset --hard`, and one merger used it to undo a failed candidate after recording the head. The reflog proves nothing was lost. A rule that permits a recorded reset for undoing an unmerged candidate is a better fit than a ban that a sensible agent breaks.

# Related Concepts
- [Folder and paperless Rinnsale implemented on one integration branch](../history/2026-12-29-folder-and-paperless-implementation.md): The session these candidates come from.
- [Robustness of directory-scoped removal](../convention/rm-rf-needs-a-verified-path.md): The convention candidate 1 became a stable note about.
