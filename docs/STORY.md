# chronik_nng: the human story

> The NNG-edition Chronik indexer for the Lotus and eCash chains, with a protobuf HTTP and WebSocket API and a TypeScript client (source: README.md; docs/CONTEXT_MAP.md).

## Purpose

chronik_nng indexes the Lotus (XPI) and eCash (XEC) blockchains into RocksDB and serves the result through a protobuf HTTP API with WebSocket subscriptions; it also ships a TypeScript client and a benchmark binary (source: CONTRIBUTING.md; docs/CONTEXT_MAP.md). It is the NNG edition because it connects to the node over NNG rather than ZMQ (source: docs/UBIQUITOUS_LANGUAGE.md).

## Who it serves

- Wallets and applications through the HTTP and WebSocket API and `chronik-client` (source: README.md; docs/CONTEXT_MAP.md).
- Operators and clients querying blocks, transactions, script history, UTXOs, SLP validity, and broadcast validation (source: README.md; docs/UBIQUITOUS_LANGUAGE.md).

## Non-negotiables

- The indexer indexes Lotus (XPI) and eCash (XEC) and exposes the documented block, tx, script-history, UTXO, SLP, and broadcast surfaces (source: README.md; docs/contexts/api/CONTEXT.md).
- Index height and tip must match node state; divergence is a critical error (`SlpIndexerError::IndexDiverged`) (source: docs/contexts/indexing/CONTEXT.md).
- The split marker output is excluded from UTXO, mempool, script-tx, and block-stats indexing and from WebSocket script broadcasts (source: docs/contexts/indexing/CONTEXT.md; docs/UBIQUITOUS_LANGUAGE.md).
- SLP burns are rejected on broadcast unless the caller sets the skip flag (source: docs/contexts/indexing/CONTEXT.md).
- The `bitcoinsuite` crates resolve by relative path, so a sibling `bitcoinsuite` checkout must sit next to this checkout (source: AGENTS.md; CONTRIBUTING.md).
- Building `chronik-rocksdb` needs libclang 15, and `make verify` is the CI contract (source: AGENTS.md; CONTRIBUTING.md).
- The repository carries the MIT license with the RaiPay LLC notice (source: LICENSE).

## Scope

In scope: the indexing pipeline, RocksDB store, HTTP and WebSocket API, process runner, TypeScript client, and benchmark harness (source: docs/CONTEXT_MAP.md).

Out of scope: the node interface crates, which live in the `bitcoinsuite` sibling and are consumed rather than owned (source: docs/CONTEXT_MAP.md).

## Why, and where its record lives

- Chronik indexes Lotus and eCash and ships the `chronik-client` TypeScript client, as recorded in the README and context map (source: README.md; docs/CONTEXT_MAP.md).
- The six bounded contexts and their contracts are recorded in `docs/CONTEXT_MAP.md` and `docs/contexts/*/CONTEXT.md` (source: docs/CONTEXT_MAP.md).
- `docs/adrs/README.md` records that no local ADRs have been accepted yet (source: docs/adrs/README.md).
- `TODO(owner): What is the recorded rationale for the NNG edition of Chronik and for indexing both XEC and XPI from this repository?`
