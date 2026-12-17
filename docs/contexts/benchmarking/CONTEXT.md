# Context: benchmarking

## Purpose

Benchmark harness for the store and index pipeline. Builds a synthetic
regtest chain in memory and feeds it through `IndexDb` to measure indexing
throughput without a node.

## Key types and modules

- `chronik-rocksdb-bench/src/main.rs`: generates 200 blocks from 101 initial
  coinbase UTXOs, weighted-random transactions, and runs the writers over a
  tempdir RocksDB.

## Invariants

- None beyond what the `db` context enforces; the harness is a measurement
  tool, not part of the served product.

## Relationships

- Depends on `db` and on bitcoinsuite test utilities
  (`bitcoinsuite-test-utils-blockchain`).
