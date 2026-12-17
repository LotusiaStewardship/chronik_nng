# Context: client

## Purpose

TypeScript client for the Chronik API in browsers and Node. Constructing a
`ChronikClient` opens no connections; each method performs its own HTTP call
or WebSocket handshake.

## Key types and modules

- `ChronikClient` (`ts/chronik-client/index.ts`): `broadcastTx`,
  `broadcastTxs`, `block`, `blocks`, `tx`, `validateUtxos`, `ws`, `history`,
  `utxos`, `waitForOpen`.
- `chronik.ts`: proto types and codecs generated from
  `chronik-http/proto/chronik.proto` by `npm run build-proto` (ts-proto with
  `forceLong=long`).
- `hex.ts`: `fromHex`, `fromHexRev`, `toHex`, `toHexRev` helpers.

## Invariants

- The base URL must start with `http://` or `https://` and must not end in
  `/`; the WS URL is derived as `ws://` or `wss://`.
- Txids travel in reversed hex: responses are converted with `toHexRev`,
  requests with `fromHexRev`.
- `chronik.ts` is generated; edit `chronik.proto` and regenerate instead of
  hand-editing.

## Relationships

- Independent of the Rust crates; its contract with `api` is `chronik.proto`
  plus the HTTP/WebSocket route table.
