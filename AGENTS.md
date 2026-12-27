# AGENTS.md

This file is for the coding agent working in this repo. Read it at the start of a session.

## What this repo is

**Hausteich** is a passive private store for one household's own data, fed by small helpers called Rinnsale and queried through a REST interface. Spec and decisions: `SPEC.md`, `SPEC-formal.md`, `STACK.md`, `RAGITE.md`. User docs: `README.md`.

License: **PolyForm Noncommercial 1.0.0** (`LICENSE`). Source-available, not OSI Open Source. Do not relicense to Apache/MIT/GPL.

## How to work here

The server and Rinnsale are Rust. The workspace lives under `crates/`: `hausteich-server` (HTTPS server, admin UI, SQLite), `hausteich-client` (pinned HTTPS client for Rinnsale, the MCP adapter and tests), `hausteich-rinnsal-imap` (the IMAP Rinnsal binary), `hausteich-mcp` (the stdio MCP adapter binary), and `hausteich-acceptance` (the offline first-cut acceptance suite and synthetic IMAP fixture), with the other Rinnsale crates added later as separate binaries/crates. The main documents are `SPEC.md`, `SPEC-formal.md`, `STACK.md`, `RAGITE.md` and `GLOSSARY.md`.

- Reference environment: `nix/reference-env` (devShell) is binding for build and test. Run them as `nix develop ./nix/reference-env -c <cmd>`, locally and in CI; local and CI must match. Nix (capitalized) is the Nix package manager, not the German word "nix" ("nothing"): in repos with this reference environment, install and use Nix on the machine for local builds and tests. Downloading the environment's derivations into `/nix/store` via `nix develop` is expected and wanted for these local builds and tests. `-c` takes a single executable, so use `bash -c '...'` for shell syntax. Add language tools there. Extra tools (browsers, native libraries, pinned binaries) each get their own flake under `nix/<purpose>`, and that flake's devShell takes the reference environment with `inputsFrom` when a command needs both. Each `flake.lock` is committed and updated by Dependabot. No Nix lock is a release input yet; that changes when a release build is configured.
- RAGite and its model: `ragite` and `ragite-models` are pinned in the workspace manifest to a full RAGite git revision (never a sibling path dependency). RAGite's `potion-multilingual-128M` weights are Git LFS files; before building or testing, run `cargo fetch --locked` and then `scripts/fetch-ragite-model.sh` in the reference environment. The script downloads/reuses the pinned files in `${XDG_CACHE_HOME:-$HOME/.cache}/hausteich/potion-multilingual-128M`, verifies their SHA-256 hashes and hydrates every Cargo checkout of the pinned RAGite revision. Never commit model weights or path dependencies; tests stay offline after hydration.
- Tests: `cargo test --workspace` must pass before anything lands on `main`. Tests stay offline: no real accounts, tokens or live services. The assembled first-cut acceptance suite runs with `nix develop ./nix/reference-env -c cargo test -p hausteich-acceptance` and exercises the server, admin UI, IMAP Rinnsal, MCP adapter and a mock IMAP mailbox end to end.
- Original fetches go through the server's in-memory fetch broker and the source's long-poll; Hausteich never stores or caches originals and never opens a connection to a Rinnsal. Source online/last-seen state is persisted in SQLite (`sources.online`, `sources.last_seen`) for the dashboard; fetch timeout and size limit default to 10 seconds and 50 MB and are configurable for tests via `FetchConfig` / `start_server_with_fetch_config`.
- The MCP adapter (`hausteich-mcp`) is a separate stdio JSON-RPC 2.0 process configured with the Hausteich URL and pinned SHA-256 fingerprint (CLI, `HAUSTEICH_*` environment or JSON config). It offers exactly three read-only tools (`search`, `get_item`, `get_original`) and maps the query interface directly: it adds no behavior, sends nothing anywhere else, and `get_original` never falls back to stored text on `503`/`410`.
- The admin dashboard metrics are aggregates in SQLite (`metrics`): search count and summed latency without storing query text, and failed authentication attempts. Chunk counts go through the search-core boundary (`SearchCore::chunk_counts`, `SearchCore::delete_source`). Revoking a Rinnsal or one source deletes items, chunks/search documents and tokens atomically in one host transaction; the dashboard is served at `/` over HTTPS with no login in the first cut.
- Release tool: `.github/scripts/release.py`, configured by `.github/release.json` (release paths, version file, assets). The release configuration is added with the first crate and release build.

## Shared rules

Team roles, labels, handover, merging and release mode: `docs/agents/team.md`. Same in every repo; change it in presets first.

### Dependabot PRs

- Commit prefixes (set in `.github/dependabot.yml`): runtime dependencies, shipped Docker base images and the Nix locks that are release inputs `fix(deps):` (patch release), dev dependencies `chore(deps-dev):`, GitHub Actions `ci(deps):`, images that are not shipped (examples, tests) and other Nix locks `chore(deps):`.
- Never merge a Dependabot PR on green CI alone. Dependabot PRs arrive with `ready-for-maintainer` (set by `.github/dependabot.yml`); Maintainer reviews the content and sets `ready-for-qa`; QA merges (squash, keep the Dependabot title). Decisions go to the owner with `ready-for-human`.
- No Dependabot PRs are handed on during a release. Release PRs from 1.0.0 on are merged only by the owner. Details: `docs/agents/team.md`.

### Commits and changes

- [Conventional Commits](https://www.conventionalcommits.org/) for every commit and squash-merge title, optional scope, `!` for breaking changes.
- Small, focused changes; keep `AGENTS.md` and docs current in the same change.
- Findings you do not fix right away become issues (matching issue form), not hidden commits.
- **Never force-push** or rewrite pushed history; do not delete tags.
- **Never write the skip-CI token** (`skip` and `ci` in square brackets, or a variant) in a commit message, not even quoted: CI and the release are skipped.

### Verify before claiming

- Run the command and cite its actual output; do not infer a result from reading code. For a bug fix, check that the test fails without the fix. State explicitly what could not be verified instead of implying it passed.
- After any push, run `git rev-list --count origin/<branch>..HEAD` and report the branch as pushed only when it prints `0`.
- Before `git reset --hard` or `git rebase`, record `git rev-parse HEAD`, so committed work is not lost.

### Versions and releases

- SemVer; `feat:` bumps minor, `fix:`/`perf:` patch, breaking changes major. Other types do not release.
- A specific version (such as 1.0) only when the owner decided it, the way the release tool supports it.
- **Never tag, bump versions or create releases by hand.** The release tool does it after CI passes on `main`.

### Third-party notices

- `THIRD_PARTY_NOTICES.md` lists everything the project contains, bundles or runs from others, taken from the real dependency metadata. Never guess a license. Update it with every dependency change and ship it with every artifact.

### Secrets

- **Never commit, print, log or paste secrets** (tokens, keys, credentials, `.env`, session files, real service responses) anywhere: code, fixtures, issues, PRs, commits. Use synthetic fixtures.
- Report security problems privately (`SECURITY.md`), never in a public issue.

### Contributions

- Outside pull requests are not accepted (see `CONTRIBUTING.md`); issues are.
- `CONTRIBUTING.md` is only for outside people; internal rules stay here.

### Website

- Site: <https://pihme.github.io/hausteich/>, generated onto `gh-pages` from outside this repo. Never edit `gh-pages` by hand or merge it into `main`.
- The repo description is the site tagline; change them together. Writing style rules for the site live with the site generator, not in this repo.

## Do not invent

- Do not reopen decisions in `SPEC.md`, `STACK.md` and `RAGITE.md`.
- The first cut is the IMAP Rinnsal with message bodies. Folders, paperless-ngx, Docling conversion, OCR and picture items are later cuts.
- RAGite is the first search core but stays behind Hausteich's internal boundary and can be replaced.
- There are no performance targets and no measurement commitments.
- Read endpoints have no application tokens in the first cut; the admin UI has no login in the first cut.
- Rinnsale are long-running processes that register for owner approval.

## Agent skills

- Issue tracker: GitHub issues in `pihme/hausteich` via `gh`, see `docs/agents/issue-tracker.md`.
- Triage labels: `docs/agents/triage-labels.md` (owners and colors in `team.md`).
- Domain docs: decisions in `SPEC.md`, `STACK.md` and `RAGITE.md`, plus `GLOSSARY.md`, see `docs/agents/domain.md`.
