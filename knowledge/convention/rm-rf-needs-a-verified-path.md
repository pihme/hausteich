---
type: Fact
title: A recursive removal needs a path verified in the same command
description: "rm -rf deleted /tmp/opencode when one worktree's target/ was meant; the commits survived in the main checkout's git, the trees did not."
tags: [incident, shell, worktrees]
generated: { by: agent/mcp, at: "2026-12-29T20:40:00Z" }
status: stable
---

On 2026-12-29 a fix agent ran `rm -rf /tmp/opencode` while clearing a worktree's `target/`. `/tmp/opencode` held four worktrees, its own `notes/` and another session's scratch.

What survived: every commit. The branches `feat/91-share-rinnsal-library` (`a407c2b`), `feat/92-content-hash`, `feat/93-copies-read` and `feat/integration-folder-paperless` (`b760e3a`) live in the main checkout's git, and the integration branch was on origin. Only uncommitted files and the notes were lost.

What to do instead:

- Clear a build with a relative name after changing into the directory: `cd <worktree> && pwd && du -sh target && rm -rf ./target`.
- Never put a variable or a glob in a `rm -rf` argument.
- Never `rm -rf` a worktree root, `/tmp/opencode`, or another session's directory.
- A worktree is rebuilt from its branch: `git worktree prune`, then `git worktree add <path> <branch>`. Losing the tree is recoverable; losing uncommitted work is not, so commit before cleaning up.

# Related Concepts
- [Retro of the folder and paperless implementation](../retros/2026-12-29-folder-and-paperless-implementation.md): The retro candidate this note fixes.
