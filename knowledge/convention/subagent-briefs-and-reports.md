---
type: Fact
title: The driving agent writes every dispatch brief and checks every report
description: "Briefs and report standards are written per call by the session's agent; they are not a repo skill. The agent checks commits, exit codes and reds before relaying a report."
tags: [subagents, dispatch, reporting, process]
generated: { by: agent/cli, at: "2026-12-30T01:20:00Z" }
status: stable
---

The owner's decision, 2026-12-30: subagent briefs and the standards a subagent reports against stay the **driving agent's** job, written per call. They are not a skill and not a repository document.

## The brief
- Built per call from the ticket plus a template the driving agent keeps.
- Names the worktree, the branch and its base, the files each step touches, the test loop ([Iterate with one package or one test](iterate-with-one-package.md)), and the report shape.
- Reads the ticket first. A brief that contradicts its ticket costs a round: #91's first brief left the fetch long-poll in the IMAP crate while the ticket said it belongs in the shared library, and the round was wasted.

## Before relaying a report
- `git log <base>..<branch>` shows commits, not only modified files. An uncommitted tree is a lost tree: one run kept everything uncommitted and only committed after being told.
- The suite log ends with a real exit code. A pasted summary over 29 binaries without names is not proof.
- The last calls contain no no-ops (`true`, a `cd` whose error `2>/dev/null` swallowed), no scratch test left in the tree, no background command still running. One probe spun 54 minutes after its agent reported done.
- Every new test's red is a line the driving agent can see in the run, not a claim.

## The report
Per criterion: met or not, the test proving it, the failing line for a new test, the command and exit code per suite, what was dropped and why, and the head SHA.

## Where the brief comes from
The template is kept by the agent, in its working notes for the session, and copied into each brief. A decision that must survive a session is filed as a knowledge note like this one; the brief itself is rebuilt from the ticket and these notes.
