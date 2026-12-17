# Contributing

This repository is Chronik (NNG edition): a Rust workspace that indexes the
Lotus (XPI) and eCash (XEC) blockchains into RocksDB and serves the result
through a protobuf HTTP API with WebSocket subscriptions, plus the TypeScript
client in `ts/chronik-client`.

## Setup

- Rust: the workspace pins its toolchain in `rust-toolchain.toml`; rustup
  picks it up automatically inside this directory.
- Sibling repository: every workspace member resolves its `bitcoinsuite-*`
  dependencies by relative path (`../../bitcoinsuite/...`). Clone
  <https://github.com/LotusiaStewardship/bitcoinsuite> next to this
  repository so the paths resolve, exactly as described in `README.md`.
- Build prerequisites (Debian/Ubuntu):
  `sudo apt-get install build-essential libssl-dev pkg-config cmake protobuf-compiler clang libclang-dev`.
  The CI workflow installs the same set.
- TypeScript client: `cd ts/chronik-client && npm install`. The package has
  no committed lockfile; report dependency updates as part of the PR.

## Verify before commit

The CI gate in `.github/workflows/verify.yml` is the contract; it checks out
the bitcoinsuite sibling and runs:

```sh
cargo test --workspace --no-run
```

CI compiles the workspace and its tests but does not execute them: the
integration tests locate node binaries through `BITCOINSUITE_BIN_DIR`, which
CI does not provision yet. Locally, with XEC/XPI node binaries available,
point `BITCOINSUITE_BIN_DIR` at their folder and run `cargo test --workspace`
(the bitcoinsuite sibling documents the binary fetch layout).

For the TypeScript client: `npm run build` type-checks and emits `dist/`;
`npm test` runs the mocha suite, whose live-data tests contact a third-party
endpoint and need that endpoint reachable.

## Branches and commits

- Branch from `master` as `<owner>/dev-<summary>`.
- Conventional commit titles with a crate scope, e.g.
  `feat(chronik-rocksdb): ...`, `fix(chronik-indexer): ...`, `docs: ...`,
  `ci: ...`. One logical change per PR.
- CI must be green on the PR before merge.
