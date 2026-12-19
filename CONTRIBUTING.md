# Contributing

This repository is Chronik (NNG edition): a Rust workspace that indexes the
Lotus (XPI) and eCash (XEC) blockchains into RocksDB and serves the result
through a protobuf HTTP API with WebSocket subscriptions, plus the TypeScript
client in `ts/chronik-client`.

## Setup

- Rust: the workspace pins its toolchain in `rust-toolchain.toml`; rustup
  picks it up automatically inside this directory.
- Sibling repository: every workspace member resolves its `bitcoinsuite-*`
  dependencies by relative path (../../bitcoinsuite/<crate>). Clone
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
make verify
```

CI compiles the workspace and its tests but does not execute them: the
integration tests locate node binaries through `BITCOINSUITE_BIN_DIR`, which
CI does not provision yet. Locally, with XEC/XPI node binaries available,
point `BITCOINSUITE_BIN_DIR` at their folder and run `cargo test --workspace`
(the bitcoinsuite sibling documents the binary fetch layout).

For the TypeScript client (in ts/chronik-client): npm run build
type-checks and emits dist/;
npm test runs the mocha suite, whose live-data tests contact a third-party
endpoint and need that endpoint reachable.

## Branches and commits

- Branch from `master`; the Multica runtime creates the card branch as
  `agent/<agent>/<issue-key>`.
- Conventional commit titles with a crate scope, e.g.
  `feat(chronik-rocksdb): ...`, `fix(chronik-indexer): ...`, `docs: ...`,
  `ci: ...`. One logical change per PR.
- CI must be green on the PR before merge.

## Pull requests

- Push the card branch and open a PR into its target base: the feature branch
  when one exists, otherwise the default branch. The PR title carries the card
  key (`LOTU-12: <summary>`).
- PR CI must be green at the reviewed head; the review gate and the readiness
  check must pass before the owner reviews.
- The owner reviews and merges. Never push the default branch, merge, rebase a
  pushed branch, or force-push.
