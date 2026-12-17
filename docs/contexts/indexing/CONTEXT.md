# Context: indexing

## Purpose

Keeps the store in sync with the chain and the mempool. It consumes node
events over the NNG pub interface, queries and broadcasts through bitcoind
RPC, applies the result to the store, and exposes typed query facades to the
api context.

## Key types and modules

- `SlpIndexer` (`chronik-indexer/src/indexer.rs`): the aggregate root. Holds
  the store (`IndexDb`), the node connections (`BitcoindRpcClient`,
  `RpcInterface`, `PubInterface`), the in-memory cache (`IndexMemData`), the
  network, the ECC instance, and the `Subscribers` registry.
- Plugin messages processed: `UpdatedBlockTip`,
  `TransactionAddedToMempool`, `TransactionRemovedFromMempool`,
  `BlockConnected`, `BlockDisconnected`, `ChainStateFlushed`.
- Query facades: `Blocks`, `Txs`, `ScriptHistory`, `Utxos`, `Tokens`
  (`blocks.rs`, `txs.rs`, `script_history.rs`, `utxos.rs`, `tokens.rs`).
- `Broadcast` (`broadcast.rs`): transaction broadcasting with SLP burn
  validation; `Subscribers` (`subscribers.rs`): the WS subscription registry.

## Invariants

- Index height and tip must match node state; divergence is a critical error
  (`SlpIndexerError::IndexDiverged`).
- The split marker output is excluded from UTXO, mempool, script-tx, and
  block-stats indexing, and from WS script broadcasts.
- SLP burns are rejected on broadcast unless the caller sets
  `skip_slp_check`.
- `time_first_seen` catch-up (`run_transient_data_catchup`) rebuilds transient
  data after a gap.

## Relationships

- Depends on `db` for persistence.
- Depends on the node interfaces (`bitcoinsuite-bitcoind`,
  `bitcoinsuite-bitcoind-nng`) that live in the bitcoinsuite sibling
  repository.
- Serves queries and broadcasts to `api`; is constructed and driven by
  `runner`.
