use std::{ffi::OsString, str::FromStr, sync::Arc, time::Duration};

use bitcoinsuite_bitcoind::instance::{BitcoindChain, BitcoindConf, BitcoindInstance};
use bitcoinsuite_bitcoind_nng::{PubInterface, RpcInterface};
use bitcoinsuite_core::{
    AddressType, BitcoinCode, Bytes, CashAddress, Hashed, Network, Script, Sha256d, ShaRmd160,
    TxOutput, BCHREG,
};
use bitcoinsuite_ecc_secp256k1::EccSecp256k1;
use bitcoinsuite_error::Result;
use bitcoinsuite_slp::{genesis_opreturn, SlpGenesisInfo, SlpTokenType};
use bitcoinsuite_test_utils::{bin_folder, is_free_tcp, pick_ports};
use bitcoinsuite_test_utils_blockchain::build_tx;
use chronik_http::{proto, ChronikServer, CONTENT_TYPE_PROTOBUF};
use chronik_indexer::SlpIndexer;
use chronik_rocksdb::{
    split_marker_tx_output, Db, IndexDb, IndexMemData, PayloadPrefix, ScriptPayload, ScriptTxsConf,
    TransientData, SPLIT_MARKER_PKH, SPLIT_MARKER_SCRIPT, SPLIT_MARKER_VALUE,
};
use futures::{SinkExt, StreamExt};
use hyper::{header::CONTENT_TYPE, StatusCode};
use pretty_assertions::assert_eq;
use prost::Message;
use tempdir::TempDir;
use tokio::{sync::RwLock, time::timeout};
use tokio_tungstenite::{connect_async, tungstenite::Message as WsMessage};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_split_marker_http_and_reorg() -> Result<()> {
    bitcoinsuite_error::install()?;

    let dir = TempDir::new("chronik-test-split-marker")?;
    let pub_url = format!("ipc://{}", dir.path().join("pub.pipe").to_string_lossy());
    let rpc_url = format!("ipc://{}", dir.path().join("rpc.pipe").to_string_lossy());
    let conf = BitcoindConf::from_chain_regtest(
        bin_folder(),
        BitcoindChain::XPI,
        vec![
            OsString::from_str(&format!("-nngpub={}", pub_url))?,
            OsString::from_str("-nngpubmsg=blkconnected")?,
            OsString::from_str("-nngpubmsg=blkdisconctd")?,
            OsString::from_str("-nngpubmsg=mempooltxadd")?,
            OsString::from_str("-nngpubmsg=mempooltxrem")?,
            OsString::from_str(&format!("-nngrpc={}", rpc_url))?,
            OsString::from_str("-splitmarkeractivationtime=0")?,
        ],
    )?;
    let mut instance = BitcoindInstance::setup(conf)?;
    instance.wait_for_ready()?;
    let pub_interface = PubInterface::open(&pub_url)?;
    let rpc_interface = RpcInterface::open(&rpc_url)?;
    let outputs_conf = ScriptTxsConf { page_size: 1000 };
    let db = Db::open(dir.path().join("index.rocksdb"))?;
    let transient_data = TransientData::open(&dir.path().join("transient.rocksdb"))?;
    let db = IndexDb::new(db, transient_data, outputs_conf);
    let bitcoind = instance.cli();
    let cache = IndexMemData::new(100);
    let slp_indexer = SlpIndexer::new(
        db,
        instance.rpc_client().clone(),
        rpc_interface,
        pub_interface,
        cache,
        Network::XPI,
        Arc::new(EccSecp256k1::default()),
    )?;
    bitcoind.cmd_string("setmocktime", &["2100000000"])?;

    let slp_indexer = Arc::new(RwLock::new(slp_indexer));
    let port = pick_ports(1)?[0];
    let server = ChronikServer {
        addr: ([127, 0, 0, 1], port).into(),
        slp_indexer: Arc::clone(&slp_indexer),
    };
    tokio::spawn(server.run());
    let mut attempt = 0i32;
    while is_free_tcp(port) {
        if attempt == 100 {
            panic!("Unable to start Chronik server");
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
        attempt += 1;
    }
    let client = reqwest::Client::new();
    let url = format!("http://127.0.0.1:{}", port);
    let ws_url = format!("ws://127.0.0.1:{}", port);

    // Mine 10 mature coinbases to anyone1 and 100 maturity blocks to burn_address
    let anyone1_script = Script::from_slice(&[0x51]);
    let anyone1_hash = ShaRmd160::digest(anyone1_script.bytecode().clone());
    let anyone1_slice = anyone1_hash.as_slice();
    let anyone1_address = CashAddress::from_hash(BCHREG, AddressType::P2SH, anyone1_hash.clone());
    bitcoind.cmd_json("generatetoaddress", &["10", anyone1_address.as_str()])?;
    let burn_address = CashAddress::from_hash(BCHREG, AddressType::P2SH, ShaRmd160::new([0; 20]));
    bitcoind.cmd_json("generatetoaddress", &["100", burn_address.as_str()])?;

    while !slp_indexer.write().await.catchup_step().await? {}
    slp_indexer.write().await.leave_catchup()?;

    let mut utxos = slp_indexer.read().await.utxos().utxos(&ScriptPayload {
        payload_prefix: PayloadPrefix::P2SH,
        payload_data: anyone1_slice.to_vec(),
    })?;
    assert_eq!(utxos.len(), 10);

    let anyone2_script = Script::from_slice(&[0x52]);
    let anyone2_hash = ShaRmd160::digest(anyone2_script.bytecode().clone());
    let anyone2_slice = anyone2_hash.as_slice();
    let marker_pkh_hex = hex::encode(SPLIT_MARKER_PKH);

    // Open two separate WebSocket clients: one subscribed to anyone2, one to the split marker P2PKH
    let (mut ws_anyone2, response) = connect_async(format!("{}/ws", ws_url)).await?;
    assert_eq!(response.status(), StatusCode::SWITCHING_PROTOCOLS);
    ws_anyone2
        .send(WsMessage::binary(
            proto::Subscription {
                script_type: "p2sh".to_string(),
                payload: anyone2_slice.to_vec(),
                is_subscribe: true,
            }
            .encode_to_vec(),
        ))
        .await?;

    let (mut ws_marker, response) = connect_async(format!("{}/ws", ws_url)).await?;
    assert_eq!(response.status(), StatusCode::SWITCHING_PROTOCOLS);
    ws_marker
        .send(WsMessage::binary(
            proto::Subscription {
                script_type: "p2pkh".to_string(),
                payload: SPLIT_MARKER_PKH.to_vec(),
                is_subscribe: true,
            }
            .encode_to_vec(),
        ))
        .await?;

    // Give the server a moment to register both subscriptions before broadcasting
    tokio::time::sleep(Duration::from_millis(50)).await;

    let utxo = utxos.pop().unwrap();
    let fee = 20_000i64;
    let burn_value = 10_000i64;
    let leftover_value = utxo.output.value - burn_value - fee;

    // Sanity check: ADR 004 enforcement is active in lotusd (tx without marker is rejected)
    let tx_no_marker = build_tx(
        utxo.outpoint.clone(),
        &anyone1_script,
        vec![
            TxOutput {
                value: burn_value,
                script: burn_address.to_script(),
            },
            TxOutput {
                value: leftover_value,
                script: anyone2_script.to_p2sh(),
            },
        ],
    );
    let response = client
        .post(format!("{}/broadcast-tx", url))
        .header(CONTENT_TYPE, CONTENT_TYPE_PROTOBUF)
        .body(
            proto::BroadcastTxRequest {
                raw_tx: tx_no_marker.ser().to_vec(),
                skip_slp_check: false,
            }
            .encode_to_vec(),
        )
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    // Build valid ADR 004 transaction with trailing -2 sat split marker output
    let tx = build_tx(
        utxo.outpoint.clone(),
        &anyone1_script,
        vec![
            TxOutput {
                value: burn_value,
                script: burn_address.to_script(),
            },
            TxOutput {
                value: leftover_value,
                script: anyone2_script.to_p2sh(),
            },
            split_marker_tx_output(),
        ],
    );

    let response = client
        .post(format!("{}/broadcast-tx", url))
        .header(CONTENT_TYPE, CONTENT_TYPE_PROTOBUF)
        .body(
            proto::BroadcastTxRequest {
                raw_tx: tx.ser().to_vec(),
                skip_slp_check: false,
            }
            .encode_to_vec(),
        )
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    let proto_tx_response = proto::BroadcastTxResponse::decode(response.bytes().await?)?;
    let txid = Sha256d::from_slice(&proto_tx_response.txid)?;
    slp_indexer.write().await.process_next_msg()?;

    // anyone2 subscriber receives AddedToMempool; marker subscriber receives NOTHING
    let msg = timeout(Duration::from_millis(200), ws_anyone2.next())
        .await?
        .unwrap()?;
    let msg = proto::SubscribeMsg::decode(msg.into_data().as_slice())?;
    assert_eq!(
        msg.msg_type,
        Some(proto::subscribe_msg::MsgType::AddedToMempool(
            proto::MsgAddedToMempool {
                txid: txid.as_slice().to_vec(),
            }
        ))
    );
    assert!(
        timeout(Duration::from_millis(100), ws_marker.next())
            .await
            .is_err(),
        "Marker P2PKH subscriber should not receive mempool notifications"
    );

    // Mempool GET /tx/:txid preserves the trailing -2 sat split marker verbatim
    let response = client.get(format!("{}/tx/{}", url, txid)).send().await?;
    assert_eq!(response.status(), StatusCode::OK);
    let proto_tx = proto::Tx::decode(response.bytes().await?)?;
    assert_eq!(proto_tx.outputs.len(), 3);
    assert_eq!(proto_tx.outputs[0].value, burn_value);
    assert_eq!(proto_tx.outputs[1].value, leftover_value);
    assert_eq!(proto_tx.outputs[2].value, SPLIT_MARKER_VALUE);
    assert_eq!(proto_tx.outputs[2].output_script, SPLIT_MARKER_SCRIPT);
    assert_eq!(proto_tx.outputs[2].spent_by, None);

    // Mempool GET /raw-tx/:txid matches serialized wire bytes
    let response = client
        .get(format!("{}/raw-tx/{}", url, txid))
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(Bytes::from_bytes(response.bytes().await?), tx.ser());

    // Mempool marker UTXOs and history are completely empty
    let response = client
        .get(format!("{}/script/p2pkh/{}/utxos", url, marker_pkh_hex))
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        proto::Utxos::decode(response.bytes().await?)?,
        proto::Utxos {
            script_utxos: vec![]
        }
    );

    let response = client
        .get(format!("{}/script/p2pkh/{}/history", url, marker_pkh_hex))
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        proto::TxHistoryPage::decode(response.bytes().await?)?,
        proto::TxHistoryPage {
            txs: vec![],
            num_pages: 0,
        }
    );

    // POST /validate-utxos on the marker outpoint (mempool phase): the marker
    // output is reported UNSPENT at height -1 (unconfirmed). This pins the
    // current API semantics: the marker output is validated like any other
    // output (matching the OP_RETURN precedent), so any future change is a
    // conscious one.
    let marker_utxo_state = validate_utxo_state(&client, &url, &txid, 2).await?;
    assert_eq!(marker_utxo_state.height, -1);
    assert!(!marker_utxo_state.is_confirmed);
    assert_eq!(
        marker_utxo_state.state,
        proto::UtxoStateVariant::Unspent as i32
    );

    // Normal recipient UTXOs in mempool work as expected
    let response = client
        .get(format!(
            "{}/script/p2sh/{}/utxos",
            url,
            hex::encode(anyone2_slice)
        ))
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    let proto_utxos = proto::Utxos::decode(response.bytes().await?)?;
    assert_eq!(proto_utxos.script_utxos.len(), 1);
    assert_eq!(proto_utxos.script_utxos[0].utxos.len(), 1);
    assert_eq!(proto_utxos.script_utxos[0].utxos[0].value, leftover_value);
    assert_eq!(proto_utxos.script_utxos[0].utxos[0].block_height, -1);

    // Mine the marker tx into block 111
    let mined_hashes = bitcoind.cmd_json("generatetoaddress", &["1", burn_address.as_str()])?;
    let block111_hash_hex = mined_hashes[0].as_str().unwrap();
    let block111_hash = Sha256d::from_hex_be(block111_hash_hex)?;
    slp_indexer.write().await.process_next_msg()?;

    // Verify WebSocket messages on BlockConnected:
    // ws_anyone2 gets BlockConnected + Confirmed(txid)
    let mut anyone2_msgs = Vec::new();
    for _ in 0..2 {
        let msg = timeout(Duration::from_millis(200), ws_anyone2.next())
            .await?
            .unwrap()?;
        anyone2_msgs.push(proto::SubscribeMsg::decode(msg.into_data().as_slice())?.msg_type);
    }
    assert!(
        anyone2_msgs.contains(&Some(proto::subscribe_msg::MsgType::BlockConnected(
            proto::MsgBlockConnected {
                block_hash: block111_hash.as_slice().to_vec(),
            }
        )))
    );
    assert!(
        anyone2_msgs.contains(&Some(proto::subscribe_msg::MsgType::Confirmed(
            proto::MsgConfirmed {
                txid: txid.as_slice().to_vec(),
            }
        )))
    );

    // ws_marker gets ONLY BlockConnected (all WS clients receive block events) and NO Confirmed(txid)
    let msg = timeout(Duration::from_millis(200), ws_marker.next())
        .await?
        .unwrap()?;
    let msg = proto::SubscribeMsg::decode(msg.into_data().as_slice())?;
    assert_eq!(
        msg.msg_type,
        Some(proto::subscribe_msg::MsgType::BlockConnected(
            proto::MsgBlockConnected {
                block_hash: block111_hash.as_slice().to_vec(),
            }
        ))
    );
    assert!(
        timeout(Duration::from_millis(100), ws_marker.next())
            .await
            .is_err(),
        "Marker P2PKH subscriber should not receive Confirmed script notifications"
    );

    // Confirmed GET /block/111 verifies BlockInfo stats and wire fidelity
    let response = client.get(format!("{}/block/111", url)).send().await?;
    assert_eq!(response.status(), StatusCode::OK);
    let proto_block = proto::Block::decode(response.bytes().await?)?;
    let block_info = proto_block.block_info.as_ref().unwrap();
    assert_eq!(block_info.height, 111);
    assert_eq!(block_info.num_txs, 2);
    assert_eq!(block_info.sum_input_sats, utxo.output.value);
    assert_eq!(
        block_info.sum_normal_output_sats,
        burn_value + leftover_value
    );
    assert_eq!(
        block_info.sum_input_sats - block_info.sum_normal_output_sats,
        fee
    );
    assert_eq!(
        block_info.num_outputs as usize,
        proto_block.txs[0].outputs.len() + proto_block.txs[1].outputs.len()
    );
    assert_eq!(proto_block.txs[1].outputs.len(), 3);
    assert_eq!(proto_block.txs[1].outputs[2].value, SPLIT_MARKER_VALUE);
    assert_eq!(
        proto_block.txs[1].outputs[2].output_script,
        SPLIT_MARKER_SCRIPT
    );

    // Confirmed GET /tx/:txid preserves marker output verbatim
    let response = client.get(format!("{}/tx/{}", url, txid)).send().await?;
    assert_eq!(response.status(), StatusCode::OK);
    let proto_tx = proto::Tx::decode(response.bytes().await?)?;
    assert_eq!(proto_tx.block.as_ref().unwrap().height, 111);
    assert_eq!(proto_tx.outputs.len(), 3);
    assert_eq!(proto_tx.outputs[2].value, SPLIT_MARKER_VALUE);
    assert_eq!(proto_tx.outputs[2].output_script, SPLIT_MARKER_SCRIPT);

    // Confirmed GET /raw-tx/:txid preserves raw wire bytes verbatim
    let response = client
        .get(format!("{}/raw-tx/{}", url, txid))
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(Bytes::from_bytes(response.bytes().await?), tx.ser());

    // Confirmed marker UTXOs and history are completely empty (HTTP + RocksDB)
    let response = client
        .get(format!("{}/script/p2pkh/{}/utxos", url, marker_pkh_hex))
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        proto::Utxos::decode(response.bytes().await?)?,
        proto::Utxos {
            script_utxos: vec![]
        }
    );

    let response = client
        .get(format!("{}/script/p2pkh/{}/history", url, marker_pkh_hex))
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        proto::TxHistoryPage::decode(response.bytes().await?)?,
        proto::TxHistoryPage {
            txs: vec![],
            num_pages: 0,
        }
    );

    {
        let indexer = slp_indexer.read().await;
        assert_eq!(
            indexer
                .db()
                .utxos()?
                .utxos(PayloadPrefix::P2PKH, &SPLIT_MARKER_PKH)?,
            vec![]
        );
        assert_eq!(
            indexer
                .db()
                .script_txs()?
                .num_pages_by_payload(PayloadPrefix::P2PKH, &SPLIT_MARKER_PKH)?,
            0
        );
        assert!(indexer
            .db_mempool()
            .utxos(PayloadPrefix::P2PKH, &SPLIT_MARKER_PKH)
            .is_none());
        assert!(indexer
            .db_mempool()
            .script_txs(PayloadPrefix::P2PKH, &SPLIT_MARKER_PKH)
            .is_none());
    }

    // POST /validate-utxos on the marker outpoint (confirmed phase): the
    // marker output is reported UNSPENT at its confirmed height, pinning
    // current API semantics
    let marker_utxo_state = validate_utxo_state(&client, &url, &txid, 2).await?;
    assert_eq!(marker_utxo_state.height, 111);
    assert!(marker_utxo_state.is_confirmed);
    assert_eq!(
        marker_utxo_state.state,
        proto::UtxoStateVariant::Unspent as i32
    );

    // Confirmed recipient UTXOs work as expected
    let response = client
        .get(format!(
            "{}/script/p2sh/{}/utxos",
            url,
            hex::encode(anyone2_slice)
        ))
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    let proto_utxos = proto::Utxos::decode(response.bytes().await?)?;
    assert_eq!(proto_utxos.script_utxos.len(), 1);
    assert_eq!(proto_utxos.script_utxos[0].utxos.len(), 1);
    assert_eq!(proto_utxos.script_utxos[0].utxos[0].value, leftover_value);
    assert_eq!(proto_utxos.script_utxos[0].utxos[0].block_height, 111);

    // Reorg / disconnect block 111
    bitcoind.cmd_string("invalidateblock", &[block111_hash_hex])?;
    // Process BlockDisconnected
    slp_indexer.write().await.process_next_msg()?;

    let response = client
        .get(format!("{}/blockchain-info", url))
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    let info = proto::BlockchainInfo::decode(response.bytes().await?)?;
    assert_eq!(info.tip_height, 110);

    // Original anyone1 UTXO is restored to all 10 confirmed coinbases before tx re-enters mempool
    let utxos_after_reorg = slp_indexer.read().await.utxos().utxos(&ScriptPayload {
        payload_prefix: PayloadPrefix::P2SH,
        payload_data: anyone1_slice.to_vec(),
    })?;
    assert_eq!(utxos_after_reorg.len(), 10);

    // Process TransactionAddedToMempool emitted when lotusd returns the disconnected tx to mempool
    slp_indexer.write().await.process_next_msg()?;

    // Marker remains absent after block disconnect and mempool re-entry
    let response = client
        .get(format!("{}/script/p2pkh/{}/utxos", url, marker_pkh_hex))
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        proto::Utxos::decode(response.bytes().await?)?,
        proto::Utxos {
            script_utxos: vec![]
        }
    );

    let response = client
        .get(format!("{}/script/p2pkh/{}/history", url, marker_pkh_hex))
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        proto::TxHistoryPage::decode(response.bytes().await?)?,
        proto::TxHistoryPage {
            txs: vec![],
            num_pages: 0,
        }
    );

    // POST /validate-utxos on the marker outpoint after disconnect: the tx is
    // back in the mempool, so the marker output is UNSPENT at height -1 again
    let marker_utxo_state = validate_utxo_state(&client, &url, &txid, 2).await?;
    assert_eq!(marker_utxo_state.height, -1);
    assert!(!marker_utxo_state.is_confirmed);
    assert_eq!(
        marker_utxo_state.state,
        proto::UtxoStateVariant::Unspent as i32
    );

    // ws_marker receives BlockDisconnected only, never Reorg(txid) or AddedToMempool(txid)
    let msg = timeout(Duration::from_millis(200), ws_marker.next())
        .await?
        .unwrap()?;
    let msg = proto::SubscribeMsg::decode(msg.into_data().as_slice())?;
    assert_eq!(
        msg.msg_type,
        Some(proto::subscribe_msg::MsgType::BlockDisconnected(
            proto::MsgBlockDisconnected {
                block_hash: block111_hash.as_slice().to_vec(),
            }
        ))
    );
    assert!(
        timeout(Duration::from_millis(100), ws_marker.next())
            .await
            .is_err(),
        "Marker P2PKH subscriber should not receive Reorg or mempool re-entry notifications"
    );

    // Reconsider block 111 and verify clean re-indexing
    bitcoind.cmd_string("reconsiderblock", &[block111_hash_hex])?;
    slp_indexer.write().await.process_next_msg()?;

    let response = client.get(format!("{}/block/111", url)).send().await?;
    assert_eq!(response.status(), StatusCode::OK);
    let proto_block = proto::Block::decode(response.bytes().await?)?;
    assert_eq!(
        proto_block
            .block_info
            .as_ref()
            .unwrap()
            .sum_normal_output_sats,
        burn_value + leftover_value
    );
    assert_eq!(proto_block.txs[1].outputs[2].value, SPLIT_MARKER_VALUE);
    assert_eq!(
        proto_block.txs[1].outputs[2].output_script,
        SPLIT_MARKER_SCRIPT
    );

    // SLP GENESIS tx carrying the ADR 004 split marker validates, broadcasts, and indexes cleanly
    let slp_utxo = utxos.pop().unwrap();
    let slp_leftover = slp_utxo.output.value - fee;
    let slp_tx = build_tx(
        slp_utxo.outpoint.clone(),
        &anyone1_script,
        vec![
            TxOutput {
                value: 0,
                script: genesis_opreturn(
                    &SlpGenesisInfo::default(),
                    SlpTokenType::Fungible,
                    None,
                    1234,
                ),
            },
            TxOutput {
                value: slp_leftover,
                script: anyone2_script.to_p2sh(),
            },
            split_marker_tx_output(),
        ],
    );
    let response = client
        .post(format!("{}/broadcast-tx", url))
        .header(CONTENT_TYPE, CONTENT_TYPE_PROTOBUF)
        .body(
            proto::BroadcastTxRequest {
                raw_tx: slp_tx.ser().to_vec(),
                skip_slp_check: false,
            }
            .encode_to_vec(),
        )
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    let slp_txid =
        Sha256d::from_slice(&proto::BroadcastTxResponse::decode(response.bytes().await?)?.txid)?;
    slp_indexer.write().await.process_next_msg()?;

    let response = client
        .get(format!("{}/token/{}", url, slp_txid))
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    let proto_token = proto::Token::decode(response.bytes().await?)?;
    assert_eq!(proto_token.initial_token_quantity, 1234);

    let response = client
        .get(format!("{}/tx/{}", url, slp_txid))
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    let proto_slp_tx = proto::Tx::decode(response.bytes().await?)?;
    assert_eq!(proto_slp_tx.outputs.len(), 3);
    assert_eq!(
        proto_slp_tx.outputs[1].slp_token.as_ref().unwrap().amount,
        1234
    );
    assert_eq!(proto_slp_tx.outputs[2].value, SPLIT_MARKER_VALUE);
    assert_eq!(proto_slp_tx.outputs[2].output_script, SPLIT_MARKER_SCRIPT);
    assert_eq!(proto_slp_tx.outputs[2].slp_token, None);

    let response = client
        .get(format!("{}/script/p2pkh/{}/utxos", url, marker_pkh_hex))
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        proto::Utxos::decode(response.bytes().await?)?,
        proto::Utxos {
            script_utxos: vec![]
        }
    );

    // MULTI-BLOCK REORG with a marker tx in BOTH disconnected blocks:
    // mine slp_tx into block 112, broadcast + mine another marker tx into
    // block 113, invalidate both blocks, reconsider both, and check the
    // marker outpoints at every step.
    let mined_hashes = bitcoind.cmd_json("generatetoaddress", &["1", burn_address.as_str()])?;
    let block112_hash_hex = mined_hashes[0].as_str().unwrap();
    let block112_hash = Sha256d::from_hex_be(block112_hash_hex)?;
    slp_indexer.write().await.process_next_msg()?;

    // slp_tx marker outpoint is UNSPENT at its confirmed height 112
    let slp_marker_state = validate_utxo_state(&client, &url, &slp_txid, 2).await?;
    assert_eq!(slp_marker_state.height, 112);
    assert!(slp_marker_state.is_confirmed);
    assert_eq!(
        slp_marker_state.state,
        proto::UtxoStateVariant::Unspent as i32
    );

    // Broadcast a second marker tx and mine it into block 113
    let tx3_utxo = utxos.pop().unwrap();
    let tx3_leftover = tx3_utxo.output.value - burn_value - fee;
    let tx3 = build_tx(
        tx3_utxo.outpoint.clone(),
        &anyone1_script,
        vec![
            TxOutput {
                value: burn_value,
                script: burn_address.to_script(),
            },
            TxOutput {
                value: tx3_leftover,
                script: anyone2_script.to_p2sh(),
            },
            split_marker_tx_output(),
        ],
    );
    let response = client
        .post(format!("{}/broadcast-tx", url))
        .header(CONTENT_TYPE, CONTENT_TYPE_PROTOBUF)
        .body(
            proto::BroadcastTxRequest {
                raw_tx: tx3.ser().to_vec(),
                skip_slp_check: false,
            }
            .encode_to_vec(),
        )
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    let tx3_txid = Sha256d::from_slice(
        &proto::BroadcastTxResponse::decode(response.bytes().await?)?.txid,
    )?;
    slp_indexer.write().await.process_next_msg()?;

    // tx3 marker outpoint is UNSPENT at height -1 while in mempool
    let tx3_marker_state = validate_utxo_state(&client, &url, &tx3_txid, 2).await?;
    assert_eq!(tx3_marker_state.height, -1);
    assert!(!tx3_marker_state.is_confirmed);
    assert_eq!(
        tx3_marker_state.state,
        proto::UtxoStateVariant::Unspent as i32
    );

    let mined_hashes = bitcoind.cmd_json("generatetoaddress", &["1", burn_address.as_str()])?;
    let block113_hash_hex = mined_hashes[0].as_str().unwrap();
    let block113_hash = Sha256d::from_hex_be(block113_hash_hex)?;
    slp_indexer.write().await.process_next_msg()?;

    // tx3 marker outpoint is UNSPENT at its confirmed height 113
    let tx3_marker_state = validate_utxo_state(&client, &url, &tx3_txid, 2).await?;
    assert_eq!(tx3_marker_state.height, 113);
    assert!(tx3_marker_state.is_confirmed);
    assert_eq!(
        tx3_marker_state.state,
        proto::UtxoStateVariant::Unspent as i32
    );

    // Invalidate BOTH blocks, disconnect order 113 then 112; each marker tx
    // returns to the mempool
    bitcoind.cmd_string("invalidateblock", &[block113_hash_hex])?;
    slp_indexer.write().await.process_next_msg()?;
    slp_indexer.write().await.process_next_msg()?;
    bitcoind.cmd_string("invalidateblock", &[block112_hash_hex])?;
    slp_indexer.write().await.process_next_msg()?;
    slp_indexer.write().await.process_next_msg()?;

    // Both marker outpoints are UNSPENT at height -1 after the double
    // disconnect and mempool re-entry
    let tx3_marker_state = validate_utxo_state(&client, &url, &tx3_txid, 2).await?;
    assert_eq!(tx3_marker_state.height, -1);
    assert!(!tx3_marker_state.is_confirmed);
    let slp_marker_state = validate_utxo_state(&client, &url, &slp_txid, 2).await?;
    assert_eq!(slp_marker_state.height, -1);
    assert!(!slp_marker_state.is_confirmed);

    // Marker script has no UTXO rows even with both marker txs mempooled
    let response = client
        .get(format!("{}/script/p2pkh/{}/utxos", url, marker_pkh_hex))
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        proto::Utxos::decode(response.bytes().await?)?,
        proto::Utxos {
            script_utxos: vec![]
        }
    );

    // Reconsider both blocks in chain order; each marker tx is re-mined
    bitcoind.cmd_string("reconsiderblock", &[block112_hash_hex])?;
    slp_indexer.write().await.process_next_msg()?;
    bitcoind.cmd_string("reconsiderblock", &[block113_hash_hex])?;
    slp_indexer.write().await.process_next_msg()?;

    // Both marker outpoints are UNSPENT at their re-confirmed heights
    let slp_marker_state = validate_utxo_state(&client, &url, &slp_txid, 2).await?;
    assert_eq!(slp_marker_state.height, 112);
    assert!(slp_marker_state.is_confirmed);
    let tx3_marker_state = validate_utxo_state(&client, &url, &tx3_txid, 2).await?;
    assert_eq!(tx3_marker_state.height, 113);
    assert!(tx3_marker_state.is_confirmed);

    let response = client
        .get(format!("{}/blockchain-info", url))
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    let info = proto::BlockchainInfo::decode(response.bytes().await?)?;
    assert_eq!(info.tip_height, 113);

    // ws_marker receives exactly the 7 undrained block events in order (the
    // earlier Connected(111) from reconsidering block 111, then Connected 112,
    // Connected 113, Disconnected 113, Disconnected 112, Connected 112,
    // Connected 113) and never any marker script event
    let expected_block_msgs = [
        (
            proto::subscribe_msg::MsgType::BlockConnected(proto::MsgBlockConnected {
                block_hash: block111_hash.as_slice().to_vec(),
            }),
            "Connected(111)",
        ),
        (
            proto::subscribe_msg::MsgType::BlockConnected(proto::MsgBlockConnected {
                block_hash: block112_hash.as_slice().to_vec(),
            }),
            "Connected(112)",
        ),
        (
            proto::subscribe_msg::MsgType::BlockConnected(proto::MsgBlockConnected {
                block_hash: block113_hash.as_slice().to_vec(),
            }),
            "Connected(113)",
        ),
        (
            proto::subscribe_msg::MsgType::BlockDisconnected(proto::MsgBlockDisconnected {
                block_hash: block113_hash.as_slice().to_vec(),
            }),
            "Disconnected(113)",
        ),
        (
            proto::subscribe_msg::MsgType::BlockDisconnected(proto::MsgBlockDisconnected {
                block_hash: block112_hash.as_slice().to_vec(),
            }),
            "Disconnected(112)",
        ),
        (
            proto::subscribe_msg::MsgType::BlockConnected(proto::MsgBlockConnected {
                block_hash: block112_hash.as_slice().to_vec(),
            }),
            "Connected(112) again",
        ),
        (
            proto::subscribe_msg::MsgType::BlockConnected(proto::MsgBlockConnected {
                block_hash: block113_hash.as_slice().to_vec(),
            }),
            "Connected(113) again",
        ),
    ];
    for (expected_msg_type, label) in expected_block_msgs {
        let msg = timeout(Duration::from_millis(200), ws_marker.next())
            .await?
            .unwrap()?;
        let msg = proto::SubscribeMsg::decode(msg.into_data().as_slice())?;
        assert_eq!(msg.msg_type, Some(expected_msg_type), "{label}");
    }
    assert!(
        timeout(Duration::from_millis(100), ws_marker.next())
            .await
            .is_err(),
        "Marker P2PKH subscriber must not receive any script events during the multi-block reorg"
    );

    instance.cleanup()?;
    Ok(())
}

/// POST /validate-utxos for a single outpoint and return its `UtxoState`,
/// asserting an OK response with exactly one state.
async fn validate_utxo_state(
    client: &reqwest::Client,
    url: &str,
    txid: &Sha256d,
    out_idx: u32,
) -> Result<proto::UtxoState> {
    let response = client
        .post(format!("{}/validate-utxos", url))
        .header(CONTENT_TYPE, CONTENT_TYPE_PROTOBUF)
        .body(
            proto::ValidateUtxoRequest {
                outpoints: vec![proto::OutPoint {
                    txid: txid.as_slice().to_vec(),
                    out_idx,
                }],
            }
            .encode_to_vec(),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let proto_validate = proto::ValidateUtxoResponse::decode(response.bytes().await.unwrap())?;
    assert_eq!(proto_validate.utxo_states.len(), 1);
    Ok(proto_validate
        .utxo_states
        .into_iter()
        .next()
        .expect("one utxo state"))
}
