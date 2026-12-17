# Context: runner

## Purpose

The process entry point. Parses the TOML configuration, opens the node
interfaces and the databases, constructs the indexer, runs the initial
catch-up, and starts the HTTP server plus the message and transient-data
loops.

## Key types and modules

- `ChronikConf` (`chronik-exe/src/main.rs`): `host`, `nng_pub_url`,
  `nng_rpc_url`, `bitcoind_rpc`, `db_path`, `transient_data_path`,
  `cache_script_history`, `network`.
- Startup order: open `PubInterface` and `RpcInterface`, open `Db` and
  `TransientData`, build `IndexDb` with `ScriptTxsConf { page_size:
  SCRIPT_TXS_PAGE_SIZE }` (1000), build `SlpIndexer`, then run the catch-up
  loop before serving.
- Main loop: receive pub-interface messages and forward them to
  `SlpIndexer::process_msg`.

## Invariants

- The config file path is the single command-line argument; missing or
  unparseable configs fail startup with dedicated errors (`NoConfigFile`,
  `OpenConfigFail`, `ReadConfigFail`, `InvalidConfigFail`).
- `network` selects the chain (`XPI` for Lotus, `XEC` for eCash).
- `db_path` and `transient_data_path` are separate RocksDB instances.

## Relationships

- Wires `indexing`, `api`, and `db`; consumes the node interfaces from the
  bitcoinsuite sibling repository.
