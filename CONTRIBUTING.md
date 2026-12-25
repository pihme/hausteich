# Contributing

Source-available under [PolyForm Noncommercial 1.0.0](LICENSE). Other licenses can be negotiated with the copyright holder.

## Contributions

This project does not accept outside code contributions at the moment, so that its licensing stays in one hand. Issues, bug reports and ideas are very welcome: please [open an issue](https://github.com/pihme/hausteich/issues/new/choose).

## Good issues

Pick the matching [issue form](https://github.com/pihme/hausteich/issues/new/choose) (bug report, feature request, documentation, question). A good report names the Hausteich version or commit, your OS and runtime versions, what you ran, what you expected and what happened.

## Security and secrets

The tracker is public. Never paste tokens, keys, credentials or real service responses into an issue. Please report vulnerabilities privately, as described in [SECURITY.md](SECURITY.md).

## Build and test locally

The repository currently holds specifications only. Once the Rust workspace exists, the planned test command is `cargo test --workspace`; the reference environment is `nix/reference-env`.

```bash
cargo test --workspace
```
