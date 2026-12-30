---
type: Fact
title: A workspace build costs 15-25 GB
description: "The 512 MB embedding model is linked into every ~660 MB integration-test binary, so one build in a fresh worktree writes 15-25 GB, and one hausteich-server suite wrote 45 GB; delete a merged worktree's target."
tags: [build, disk, cargo, tests]
generated: { by: agent/mcp, at: "2026-12-28T22:45:39Z" }
status: stable
---

Measured 2026-12-28 while implementing the IMAP first-cut. Machine has 98 GB; the session hit zero bytes free twice.

One `cargo test --workspace` build in a fresh worktree writes 15–25 GB. The cause is the test binaries, not the sources: each integration-test executable is ~660 MB because the 512 MB `~/.cache/hausteich/potion-multilingual-128M/model.safetensors` is baked into `ragite-models` with `include_bytes!` and copied into every executable that links it. There are ~20 test targets, and Cargo keeps a copy per fingerprint.

One binary measured with `size -A`:

| section | size |
| --- | --- |
| `.rodata` | 532.5 MB |
| debug sections | 100.9 MB |
| `.text` | 16.1 MB |
| total | 655.1 MB |

So debug info is ~15 %, and `CARGO_PROFILE_TEST_DEBUG=0` saves about 2.4 GB across a build, not the bulk. The links are in `target/debug/build/<pkg>/<hash>/out/` in this Cargo version, not `target/debug/deps`.

What keeps it manageable:

- Delete a worktree `target` as soon as its branch merges (`rm -rf <worktree>/target`). This was worth 25, 26, 18, 15 and 19 GB at different points; the checkout itself is ~1.5 MB.
- One `cargo test --workspace` per change. A retry loop until green multiplies the build cost by the number of attempts.
- Run clippy and the test suite in the same tree only when both are needed; each keeps its own artifact set.
- Build with `CARGO_PROFILE_TEST_DEBUG=0` and delete `target/debug/incremental` before a long run when space is tight.
- Stale fingerprints are kept: a test target whose hash changed leaves its old ~660 MB binary behind.

Freeing things that are not the build: `cargo clean` in the main checkout, `docker image prune -a` (10 GB of unused images on this machine), and old `/tmp/opencode` scratch.

## One package suite can cost more than the whole workspace figure

Measured 2026-12-30 on the audit wave (issues #114 to #126): a single `cargo test -p hausteich-server` in its own worktree wrote **45 GB**, so the 15–25 GB figure above is not an upper bound. The cost sits in that crate's own build directory: `target/debug/build/hausteich-server/` 18 GB, `hausteich-rinnsal-imap/` 12 GB, `hausteich-rinnsal-folder/` 6.3 GB, plus 62 binaries over 500 MB. `target/debug/incremental` was 4 KB, so it was not the cause; the crate has the most test targets, and each links the model.

- Budget the disk per builder before dispatching, not after a link fails. Six implementers in parallel are not six times 15 GB; `hausteich-server` alone is 45 GB.
- Check `du -sh <worktree>/target/debug/build/*` first when a build outgrows the figure; a retry loop and a large crate's target count look identical from `df` alone.
- A builder reclaims space only inside its own worktree. In this wave one deleted the `target/` of two worktrees it did not own, including the integration branch's ([A recursive removal needs a path verified in the same command](rm-rf-needs-a-verified-path.md)). The brief must say: leave other worktrees' caches alone and report the shortage instead.
- The driving agent clears a merged ticket's `target/` as soon as it is merged (done for #118 in that wave, worth 9.2 GB), and passes `CARGO_PROFILE_TEST_DEBUG=0` to the suites it runs itself.

# Related Concepts
- [IMAP first-cut implementation](../history/2026-12-28-imap-implementation.md): The session that measured this and hit the limit twice.
- [IMAP first-cut implementation](../history/2026-12-28-imap-implementation.md): Measured during that session, which hit zero bytes free twice.
- [Attachment path, pond item, Docling classification, and the long-poll waiter](../history/2026-12-28-imap-architecture-review.md): This session kept to one package test at a time and turned test debug info off.
