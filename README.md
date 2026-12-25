# Hausteich

Working title. A private store for one household's own data, the small counterpart of a data lake: the pond by the house. Part of [Doce Lar](https://github.com/pihme/doce-lar).

Status: the tracer bullet is implemented: HTTPS with a self-signed certificate, Rinnsal registration and owner approval in the admin UI, item intake with chunking/indexing, versioned replacement, deletion with parent cascade, paged item listing, item reads, search and SQLite storage. Originals, revocation, the IMAP Rinnsal and the MCP adapter follow in later issues.

## What it is

Hausteich is passive. It has an owner-facing admin web UI for approving Rinnsale and watching the pond, but no search UI. It takes in what it is handed, indexes it, and answers search queries. It does not read mailboxes, document archives or folders itself.

- **Sources** are where the data lives: a mailbox, a document archive, a folder on a computer.
- A **Rinnsal** (German for trickle; plural Rinnsale) is a long-running helper process that draws from one or more sources and fills the pond. Rinnsale live in this repository, one directory each.
- **Applications** ask the pond. The search interface lives in the application, not in Hausteich.

## First goal

Find an old mail or document by describing it. Three Rinnsale, built in this order: one for IMAP mailboxes, one for folders on a computer, one for the paperless-ngx archive. They fill the pond through one intake interface; an existing MCP client is the first application. Details: [SPEC.md](SPEC.md), formal requirements: [SPEC-formal.md](SPEC-formal.md), assumptions: [STACK.md](STACK.md), derived RAGite requirements: [RAGITE.md](RAGITE.md), glossary: [GLOSSARY.md](GLOSSARY.md).

## Principles

- Embeddings are computed locally.
- A language model is optional and sits on top of the search. It is reached through an OpenAI-compatible endpoint, so it can be local or a chosen provider, later possibly a different one per privacy level.
- An AI that reads the pond only reads. It has no tool that sends anything.

## Requirements

The server and Rinnsale are Rust. The toolchain and build/test environment is the Nix reference environment in `nix/reference-env`; use it for every build and test.

The workspace under `crates/` has:

- `crates/hausteich-server` — the HTTPS server, admin UI and SQLite storage.
- `crates/hausteich-client` — the pinned HTTPS client used by Rinnsale and tests (SHA-256 certificate pinning, registration polling).

Later crates for the IMAP Rinnsal and the MCP adapter are added under `crates/` as separate binaries/crates.

## Getting started

```bash
git clone https://github.com/pihme/hausteich.git
cd hausteich
nix develop ./nix/reference-env -c cargo test --workspace
```

Run the server:

```bash
nix develop ./nix/reference-env -c cargo run -p hausteich-server -- \
  --data-dir ./hausteich-data --listen 0.0.0.0:8443
```

On first start the server generates a self-signed certificate and prints its URL and SHA-256 fingerprint. The admin UI is served at `https://<host>:8443/`; the browser accepts the self-signed warning once. Rinnsale are configured with the server URL and the certificate fingerprint and pin it.

Implemented HTTPS endpoints:

- `POST /v1/registrations` — propose a Rinnsal name and one or more sources; returns a registration id and secret.
- `GET /v1/registrations/{registration}` with `Authorization: Bearer <secret>` — answers `pending`, `approved` (with sources and source tokens) or `denied`.
- `PUT /v1/sources/{source}/items/{id}` with `Authorization: Bearer <source token>` — deliver an item with common fields and custom `fields` (201 for a new id, 200 for the same version or a replacement). A new version replaces the stored text, all common and custom fields and chunks as a whole, keeping the same doc id. Attachments require a held `parent`.
- `GET /v1/sources/{source}/items/{id}` — read the stored text and all fields of one item.
- `DELETE /v1/sources/{source}/items/{id}` with `Authorization: Bearer <source token>` — remove the item, its chunks and the items that name it as `parent` (descendants); answers `204`, also for an unknown id.
- `GET /v1/sources/{source}/items?after={id}&limit={n}` — paged item list in id order; answers `{"items": [{"id": "...", "version": "..."}]}`. `after` is exclusive by id; `limit` is 1 to 1000 and defaults to 100. Invalid limits answer `422`, an unknown source `404`.
- `POST /v1/search` — search with `query`, `filters` (`sources`, `kinds`, `author`, `after`, `before`, `container`) and `limit`; answers `{"hits": [...]}` with one grouped hit per item, up to three best passages, item score equal to best chunk score and all item metadata fields.
- `GET /v1/tls-fingerprint` — the certificate SHA-256 fingerprint (also shown in the admin UI).
- `GET /` — admin UI: pending registrations, edit proposed source names and kinds, save, approve or deny.
- `POST /admin/registrations/{registration}` — admin form action endpoint (`action=save|approve|deny`).

The search and index core sits behind Hausteich's internal boundary in `crates/hausteich-server/src/search`. Until the RAGite crates land, a temporary local SQLite backend in that boundary provides chunking for the four accepted formats, title context, deterministic offline embeddings, full-text search with the six filters and the recorded `potion-multilingual-128M` model descriptor.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). Security issues: [SECURITY.md](SECURITY.md).

## How this project is built

Hausteich is developed agent-first. AI coding agents write all code,
tests, and documentation, and review each other's changes, under human
direction: specs, design decisions, and acceptance based on observed
behaviour and test results. No human reads the code line by line. This
is a deliberate choice. Quality rests on automated tests, CI, and
independent agent review.

Evaluate the code against your own requirements before you depend on it.
Found a problem? Open an issue.

## License

[PolyForm Noncommercial 1.0.0](LICENSE). Third-party software and its licenses: [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
