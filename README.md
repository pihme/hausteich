# Hausteich

Working title. A private store for one household's own data, the small counterpart of a data lake: the pond by the house. Part of [Doce Lar](https://github.com/pihme/doce-lar).

Status: just started. Nothing is built yet.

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

The server and Rinnsale are Rust. The exact workspace layout and toolchain versions are added with the first implementation; the reference environment is `nix/reference-env`.

## Getting started

```bash
git clone https://github.com/pihme/hausteich.git
cd hausteich
nix develop ./nix/reference-env -c cargo test --workspace
```

The repository currently holds specifications only; build and run steps follow with the first implementation.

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
