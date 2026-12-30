# Convention
* [in-progress is not a label here](labels.md) - pihme/hausteich does not define the in-progress label, and missing labels are not created.
* [How a knowledge folder is added](okf-folders.md) - A new OKF folder is created by its first concept. The id index is reserved, the root index is not updated, and a markdown link does not clear an orphan.
* [A workspace build costs 15-25 GB](workspace-build-disk-cost.md) - The 512 MB embedding model is linked into every ~660 MB integration-test binary, so one build in a fresh worktree writes 15-25 GB; delete a merged worktree's target.
* [The pond has two different 503s](two-kinds-of-503.md) - An empty 503 body is original_unavailable (no long-poll waiter); a JSON busy error is StorageError::Busy. The body tells them apart.
* [A recursive removal needs a path verified in the same command](rm-rf-needs-a-verified-path.md) - rm -rf deleted /tmp/opencode when one worktree's target was meant; commits survive in git, uncommitted work and notes do not.
* [Format once before a push and after a merge](format-at-the-merge.md) - No pre-commit hook and no per-commit fmt; the merger formats once before a push and after a merge (owner decision 2026-12-30).
* [Iterate with one package or one test, gate the workspace once per wave](iterate-with-one-package.md) - cargo check -p, one --test run, one package suite; one workspace suite per merge wave. The loop goes into each subagent's brief, not AGENTS.md.
* [The driving agent writes every dispatch brief and checks every report](subagent-briefs-and-reports.md) - Briefs and report standards are written per call by the session's agent; commits, exit codes and reds are checked before a relay.
