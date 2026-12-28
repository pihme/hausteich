---
type: Fact
title: A workspace build costs 15-25 GB
description: "The 512 MB embedding model is linked into every ~660 MB integration-test binary, so one build in a fresh worktree writes 15-25 GB; delete a merged worktree's target."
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

# Related Concepts
- [IMAP first-cut implementation](../history/2026-12-28-imap-implementation.md): The session that measured this and hit the limit twice.
- [IMAP first-cut implementation](../history/2026-12-28-imap-implementation.md): Measured during that session, which hit zero bytes free twice.
- [Attachment path, pond item, Docling classification, and the long-poll waiter](../history/2026-12-28-imap-architecture-review.md): This session kept to one package test at a time and turned test debug info off.
