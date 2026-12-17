# Context: api

## Purpose

The HTTP and WebSocket surface. Converts protobuf requests and responses,
validates input, applies pagination caps, serves block, tx, script, token,
and UTXO queries, broadcasts transactions, and delivers WS subscriptions.

## Key types and modules

- `ChronikServer` (`server.rs`): the axum router. Page caps:
  `DEFAULT_PAGE_SIZE` 25, `MAX_HISTORY_PAGE_SIZE` 200,
  `MAX_BLOCKS_PAGE_SIZE` 500.
- Routes: `POST /broadcast-tx`, `POST /broadcast-txs`,
  `GET /blockchain-info`, `GET /blocks/:start/:end`,
  `GET /block/:hash_or_height`, `GET /tx/:txid`, `GET /raw-tx/:txid`,
  `GET /token/:token_id`, `GET /script/:type/:payload/history`,
  `GET /script/:type/:payload/utxos`, `POST /validate-utxos`, `GET /ws`.
- `protobuf.rs`: prost encode/decode and `CONTENT_TYPE_PROTOBUF`.
- `convert.rs`: store types to proto messages (including the split marker
  output, round-trip tested).
- `validation.rs`: Content-Type enforcement for protobuf bodies.
- `proto/chronik.proto`: the wire contract, shared with the TypeScript client.

## Invariants

- WS notifications use the subscription enums:
  `AddedToMempool`/`RemovedFromMempool`/`Confirmed`/`Reorg` for scripts,
  `BlockConnected`/`BlockDisconnected` for blocks.
- Pagination is capped server-side; history queries return most recent first.
- Unknown txids, blocks, and tokens surface as not-found errors, not panics.

## Relationships

- Depends on `indexing` (`SlpIndexer` queries and broadcasts) and on `db`
  types (`ScriptPayload`).
- Consumed by `client` through the proto contract and route table; started by
  `runner`.
