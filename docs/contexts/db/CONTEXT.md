# Context: db

## Purpose

Owns all persistence: a RocksDB database with typed column families,
per-area writers and readers, an in-memory mempool overlay, a separate
transient-data database, schema versioning, and timing instrumentation.

## Key types and modules

- `Db` (`db.rs`): opens the database and registers the column families of
  every writer (`DbSchema`, `BlockWriter`, `BlockStatsWriter`, `TxWriter`,
  `ScriptTxsWriter`, `UtxosWriter`, `SpendsWriter`, `SlpWriter`).
- `IndexDb` (`indexdb.rs`): aggregates `Db`, `TransientData`, `Timings`, and
  `ScriptTxsConf`; `IndexMemData` holds the script-txs cache.
- Ordering and encoding: `TxNum`/`TxNumOrd` and `BlockHeight`/
  `BlockHeightOrd`, stored big-endian so ranges sort ascending (`txs.rs`,
  `blocks.rs`); raw block and tx data addressed by `file_num` + `data_pos`.
- Script categorization: `ScriptPayload`, `PayloadPrefix`, and
  `script_payloads` (`script_payload.rs`).
- Mempool overlay: `MempoolData`, `MempoolTxEntry`, `UtxoDelta`,
  `MempoolDeleteMode::{Remove, Mined}` (`mempool_data.rs`), and
  `MempoolSlpData` (`mempool_slp_data.rs`).
- Transient data: `TransientData`, `TransientDataWriter`,
  `TransientBlockDataReader` (`transient_data.rs`).
- Schema versioning: `DbSchema`, `DB_SCHEMA_VERSION` (`db_schema.rs`).
- Secondary indexes: generic `Index<I: Indexable>` with ordered-list merge
  operators (`index.rs`, `merge_ops.rs`).
- Instrumentation: `Timings` (`timings.rs`), aggregated as `IndexTimings`.

## Invariants

- The database version must equal `DB_SCHEMA_VERSION`; a mismatch fails
  startup and directs at re-indexing or upgrading the indexer.
- The split marker output is exempt from the UTXO, script-tx, block-stats,
  and mempool writers (`split_marker.rs`).
- Script-tx pages are bounded by `ScriptTxsConf.page_size`.

## Relationships

- Depends on `bitcoinsuite-core` and `bitcoinsuite-slp` types from the
  bitcoinsuite sibling repository.
- Depended on by `indexing`, `api` (types only), and `benchmarking`.
