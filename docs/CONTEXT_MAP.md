# Context map

This repository is Chronik (NNG edition): a chain indexer for the Lotus (XPI)
and eCash (XEC) blockchains. It consumes node events over RPC and NNG, writes
a RocksDB index, and serves the index over a protobuf HTTP API with WebSocket
subscriptions; it also ships a TypeScript client and a benchmark binary. Six
bounded contexts are in use.

## Contexts

| Context       | Responsibility                                                                                                            | Owns                                          |
| ------------- | ------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------- |
| `indexing`    | The index pipeline: consume node events, keep UTXO, script history, SLP token, and mempool state in sync, broadcast txs with SLP burn checks, handle reorgs | `chronik-indexer/`                            |
| `db`          | The RocksDB store: column families, tx ordering, writers and readers for blocks, txs, script history, UTXOs, spends, SLP, the mempool overlay, transient data, schema versioning, timings | `chronik-rocksdb/`                            |
| `api`         | The HTTP and WebSocket surface: protobuf conversion, input validation, pagination, subscriptions                         | `chronik-http/`, `chronik-http/proto/chronik.proto` |
| `runner`      | Process entry: parse `chronik.conf`, wire node interfaces, store, indexer, and server                                    | `chronik-exe/`                                |
| `client`      | TypeScript client for the API: `ChronikClient`, generated proto types, hex helpers                                        | `ts/chronik-client/`                          |
| `benchmarking` | Synthetic-chain benchmark harness that measures the store and index pipeline                                              | `chronik-rocksdb-bench/`                      |

## Relationships

- `indexing` depends on `db` for all persistence and on the node interfaces
  (`bitcoinsuite-bitcoind`, `bitcoinsuite-bitcoind-nng`) that live in the
  bitcoinsuite sibling repository.
- `api` depends on `indexing`: queries and broadcasts go through `SlpIndexer`;
  it also uses `db` types for script payloads.
- `runner` wires `indexing`, `api`, and `db`, and owns the node connection
  configuration.
- `client` is independent of the Rust crates; its contract with `api` is
  `chronik.proto` plus the HTTP/WebSocket route table.
- `benchmarking` depends on `db` and on bitcoinsuite test utilities.

## Open questions

- The node interface context lives in the bitcoinsuite sibling repository and
  is consumed, not owned, here; no sibling commit is recorded in-tree, so CI
  fetches the sibling at master.
- The database schema version (100) has no in-repo migration guide; version
  mismatch errors currently point at re-indexing or upgrading the indexer.
