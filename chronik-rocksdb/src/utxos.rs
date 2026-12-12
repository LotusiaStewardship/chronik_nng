use std::{
    cmp::Ordering,
    collections::{hash_map::Entry, HashMap},
};

use bitcoinsuite_core::{OutPoint, Sha256d, TxOutput, UnhashedTx};
use bitcoinsuite_error::{ErrorMeta, Result};
use byteorder::LE;
use rayon::iter::{IntoParallelIterator, ParallelIterator};
use rocksdb::{ColumnFamilyDescriptor, Options, WriteBatch};
use thiserror::Error;
use zerocopy::{AsBytes, FromBytes, Unaligned, U32, U64};

use crate::{
    data::interpret_slice, is_split_marker_tx_output, outpoint_data::OutpointData,
    script_payload::script_payloads, Db, OutpointEntry, PayloadPrefix, Timings, TxNum, TxReader,
    CF,
};

pub const CF_UTXOS: &str = "utxos";

const MASK_VALUE: u64 = 0x7fff_ffff_ffff_ffff;
const MASK_IS_PARTIAL_SCRIPT: u64 = 0x8000_0000_0000_0000;

/*
utxos:
script -> [(tx_num, out_idx, field)]
*/

pub struct UtxosWriter<'a> {
    db: &'a Db,
}

pub struct UtxosReader<'a> {
    db: &'a Db,
    cf_utxos: &'a CF,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UtxoEntry {
    pub outpoint: OutpointEntry,
    pub value: i64,
    pub is_partial_script: bool,
}

#[derive(Debug, Clone, FromBytes, AsBytes, Unaligned, PartialEq, Eq)]
#[repr(C)]
struct UtxoData {
    outpoint: OutpointData,
    field: U64<LE>,
}

#[derive(Debug, Error, ErrorMeta, PartialEq, Eq)]
pub enum UtxosError {
    #[critical()]
    #[error("Unknown input spent: {0:?}")]
    UnknownInputSpent(OutPoint),

    #[critical()]
    #[error("Inconsistent DB state, UTXO already exists: {0:?}")]
    InconsistentDbUtxoAlreadyExists(OutpointData),

    #[critical()]
    #[error("Inconsistent DB state, UTXO doesn't exists: {0:?}")]
    InconsistentDbUtxoDoesntExists(OutpointData),

    #[critical()]
    #[error("Inconsistent DB state, spent split marker output: {0:?}")]
    InconsistentDbSpentSplitMarker(OutPoint),
}

use self::UtxosError::*;

fn _assert_utxos_writer_send_sync() {
    _assert_send_sync(|_: UtxosWriter| ());
}
fn _assert_send_sync<T: Send + Sync>(_: impl Fn(T)) {}

impl<'a> UtxosWriter<'a> {
    pub fn add_cfs(columns: &mut Vec<ColumnFamilyDescriptor>) {
        let options = Options::default();
        columns.push(ColumnFamilyDescriptor::new(CF_UTXOS, options));
    }

    pub fn new(db: &'a Db) -> Result<Self> {
        let _ = db.cf(CF_UTXOS)?;
        Ok(UtxosWriter { db })
    }

    pub fn insert_block_txs<'b>(
        &self,
        batch: &mut WriteBatch,
        first_tx_num: TxNum,
        txids_fn: impl Fn(usize) -> &'b Sha256d,
        txs: &[UnhashedTx],
        block_spent_output_fn: impl Fn(/*tx_idx:*/ usize, /*out_idx:*/ usize) -> &'b TxOutput,
        input_tx_nums: &[Vec<u64>],
    ) -> Result<Timings> {
        let mut tx_num = first_tx_num;
        let mut new_tx_nums = HashMap::new();
        let mut timings = Timings::default();
        timings.start_timer();
        // All new outpoints (tx_num, out_idx) from outputs by script
        let mut output_outpoints = HashMap::new();
        for (tx_idx, tx) in txs.iter().enumerate() {
            let txid = txids_fn(tx_idx);
            new_tx_nums.insert(txid.clone(), tx_num);
            for (out_idx, output) in tx.outputs.iter().enumerate() {
                // ADR 004: like lotusd's coin rule (coins.cpp AddCoin), ANY
                // output with the marker script and the -2 value is never a
                // coin, regardless of position or coinbase status.
                if is_split_marker_tx_output(output) {
                    continue;
                }
                for script_payload_state in script_payloads(&output.script) {
                    let script_payload = script_payload_state.payload.into_vec();
                    let outpoints = output_outpoints.entry(script_payload).or_insert(vec![]);
                    outpoints.push(UtxoEntry {
                        outpoint: OutpointEntry {
                            tx_num,
                            out_idx: out_idx as u32,
                        },
                        value: output.value,
                        is_partial_script: script_payload_state.is_partial,
                    });
                }
            }
            tx_num += 1;
        }
        timings.stop_timer("prepare_insert");
        timings.start_timer();
        // Updated UTXOs by script, with new outpoints inserted
        let new_insert_utxos = output_outpoints
            .into_par_iter()
            .map(|(script_payload, outpoints)| {
                let value = self.db.get(self.cf_utxos(), &script_payload)?;
                let mut db_outpoints = match &value {
                    Some(value) => interpret_slice::<UtxoData>(value)?.to_vec(),
                    None => vec![],
                };
                for utxo_entry in outpoints {
                    let utxo_entry = UtxoData::from(utxo_entry);
                    match db_outpoints.binary_search(&utxo_entry) {
                        Err(idx) => db_outpoints.insert(idx, utxo_entry),
                        Ok(_) => {
                            return Err(InconsistentDbUtxoAlreadyExists(utxo_entry.outpoint).into())
                        }
                    }
                }
                Ok((script_payload, db_outpoints))
            })
            .collect::<Result<HashMap<_, _>>>()?;
        timings.stop_timer("insert");
        timings.start_timer();
        // All destroyed outpoints (tx_num, out_idx) by script
        let mut input_outpoints = HashMap::new();
        for (tx_pos, (tx, input_tx_nums)) in txs.iter().skip(1).zip(input_tx_nums).enumerate() {
            for (input_idx, (input, spent_tx_num)) in tx
                .inputs
                .iter()
                .zip(input_tx_nums.iter().cloned())
                .enumerate()
            {
                let spent_output = block_spent_output_fn(tx_pos, input_idx);
                // A spent split marker output means chain/index divergence:
                // marker outputs are exempt from indexing, so a block spending
                // one can only be reconciled with lotusd if the marker was in
                // lotusd's UTXO set, which must never happen. Hard-error
                // instead of packing the -2 value through the UTXO field mask.
                if is_split_marker_tx_output(spent_output) {
                    return Err(InconsistentDbSpentSplitMarker(input.prev_out.clone()).into());
                }
                for script_payload in script_payloads(&spent_output.script) {
                    let script_payload = script_payload.payload.into_vec();
                    let outpoints = input_outpoints.entry(script_payload).or_insert(vec![]);
                    outpoints.push((spent_tx_num, input.prev_out.out_idx));
                }
            }
        }
        timings.stop_timer("prepare_delete");
        timings.start_timer();
        // Updated UTXOs by script, with destroyed outpoints deleted.
        // Overrides entries which are also present in new_insert_utxos.
        let new_delete_utxos = input_outpoints
            .into_par_iter()
            .map(|(script_payload, spent_outpoints)| {
                let mut outpoints = match new_insert_utxos.get(&script_payload) {
                    Some(outpoints) => outpoints.clone(),
                    None => match self.db.get(self.cf_utxos(), &script_payload)? {
                        Some(value) => interpret_slice::<UtxoData>(&value)?.to_vec(),
                        None => vec![],
                    },
                };
                for (tx_num, out_idx) in spent_outpoints {
                    let utxo_data = UtxoData {
                        outpoint: OutpointData {
                            tx_num: tx_num.into(),
                            out_idx: U32::new(out_idx),
                        },
                        field: 0.into(),
                    };
                    match outpoints.binary_search(&utxo_data) {
                        Ok(idx) => {
                            outpoints.remove(idx);
                        }
                        Err(_) => {
                            return Err(InconsistentDbUtxoDoesntExists(utxo_data.outpoint).into())
                        }
                    }
                }
                Ok((script_payload, outpoints))
            })
            .collect::<Result<HashMap<_, _>>>()?;
        timings.stop_timer("delete");
        timings.start_timer();
        for (key, value) in &new_delete_utxos {
            match value.is_empty() {
                true => batch.delete_cf(self.cf_utxos(), key),
                false => batch.put_cf(self.cf_utxos(), key, value.as_bytes()),
            }
        }
        for (key, value) in new_insert_utxos {
            if new_delete_utxos.contains_key(&key) {
                // new_delete_utxos overrides new_insert_utxos, so no update
                continue;
            }
            match value.is_empty() {
                true => batch.delete_cf(self.cf_utxos(), key),
                false => batch.put_cf(self.cf_utxos(), key, value.as_bytes()),
            }
        }
        timings.stop_timer("update_batch");
        Ok(timings)
    }

    pub fn delete_block_txs<'b>(
        &self,
        batch: &mut WriteBatch,
        first_tx_num: TxNum,
        txids_fn: impl Fn(usize) -> &'b Sha256d,
        txs: &[UnhashedTx],
        block_spent_output_fn: impl Fn(/*tx_idx:*/ usize, /*out_idx:*/ usize) -> &'b TxOutput,
    ) -> Result<()> {
        let mut new_tx_nums = HashMap::new();
        for tx_idx in 0..txs.len() {
            let txid = txids_fn(tx_idx);
            new_tx_nums.insert(txid.clone(), first_tx_num + tx_idx as TxNum);
        }
        let tx_reader = TxReader::new(self.db)?;
        let mut new_utxos = HashMap::<Vec<u8>, Vec<UtxoData>>::new();
        for (tx_pos, tx) in txs.iter().skip(1).enumerate() {
            for (input_idx, input) in tx.inputs.iter().enumerate() {
                let spent_output = block_spent_output_fn(tx_pos, input_idx);
                // Same guard as `insert_block_txs`: re-creating a UTXO from a
                // spent split marker output would write the -2 value masked to
                // ~i64::MAX under the marker payload. The marker is never in
                // the UTXO set, so a spent marker means chain/index divergence
                // and must fail loudly.
                if is_split_marker_tx_output(spent_output) {
                    return Err(InconsistentDbSpentSplitMarker(input.prev_out.clone()).into());
                }
                let spent_tx_num = match new_tx_nums.get(&input.prev_out.txid) {
                    Some(&tx_num) => tx_num,
                    None => tx_reader
                        .tx_num_by_txid(&input.prev_out.txid)?
                        .ok_or_else(|| UnknownInputSpent(input.prev_out.clone()))?,
                };
                for script_payload_state in script_payloads(&spent_output.script) {
                    let script_payload = script_payload_state.payload.into_vec();
                    update_map_or_db_entry(
                        self.db,
                        self.cf_utxos(),
                        &mut new_utxos,
                        script_payload,
                        |outpoints| {
                            let utxo_data = UtxoData::from(UtxoEntry {
                                outpoint: OutpointEntry {
                                    tx_num: spent_tx_num,
                                    out_idx: input.prev_out.out_idx,
                                },
                                value: spent_output.value,
                                is_partial_script: script_payload_state.is_partial,
                            });
                            if let Err(idx) = outpoints.binary_search(&utxo_data) {
                                outpoints.insert(idx, utxo_data);
                            }
                        },
                    )?;
                }
            }
        }
        let mut tx_num = first_tx_num;
        for tx in txs.iter() {
            for (out_idx, output) in tx.outputs.iter().enumerate() {
                // Same lotusd coin rule as `insert_block_txs` (ADR 004):
                // skip every -2 marker-script output, position-agnostic.
                if is_split_marker_tx_output(output) {
                    continue;
                }
                for script_payload in script_payloads(&output.script) {
                    let script_payload = script_payload.payload.into_vec();
                    update_map_or_db_entry(
                        self.db,
                        self.cf_utxos(),
                        &mut new_utxos,
                        script_payload,
                        |outpoints| {
                            let utxo_data = UtxoData {
                                outpoint: OutpointData {
                                    tx_num: tx_num.into(),
                                    out_idx: U32::new(out_idx as u32),
                                },
                                field: 0.into(),
                            };
                            if let Ok(idx) = outpoints.binary_search(&utxo_data) {
                                outpoints.remove(idx);
                            }
                        },
                    )?;
                }
            }
            tx_num += 1;
        }
        for (key, value) in new_utxos {
            match value.is_empty() {
                true => batch.delete_cf(self.cf_utxos(), key),
                false => batch.put_cf(self.cf_utxos(), key, value.as_bytes()),
            }
        }
        Ok(())
    }

    fn cf_utxos(&self) -> &CF {
        self.db.cf(CF_UTXOS).unwrap()
    }
}

impl<'a> UtxosReader<'a> {
    pub fn new(db: &'a Db) -> Result<Self> {
        let cf_utxos = db.cf(CF_UTXOS)?;
        Ok(UtxosReader { db, cf_utxos })
    }

    pub fn utxos(&self, prefix: PayloadPrefix, payload_data: &[u8]) -> Result<Vec<UtxoEntry>> {
        let script_payload = [[prefix as u8].as_ref(), payload_data].concat();
        let value = match self.db.get(self.cf_utxos, &script_payload)? {
            Some(value) => value,
            None => return Ok(vec![]),
        };
        let entries = interpret_slice::<UtxoData>(&value)?
            .iter()
            .cloned()
            .map(Into::into)
            .collect();
        Ok(entries)
    }
}

fn update_map_or_db_entry<'a>(
    db: &Db,
    cf: &CF,
    map: &'a mut HashMap<Vec<u8>, Vec<UtxoData>>,
    key: Vec<u8>,
    f: impl Fn(&mut Vec<UtxoData>),
) -> Result<()> {
    let mut utxo_entry;
    let value = match map.entry(key) {
        Entry::Occupied(entry) => {
            utxo_entry = entry;
            utxo_entry.get_mut()
        }
        Entry::Vacant(vacant) => match db.get(cf, vacant.key())? {
            Some(value) => vacant.insert(interpret_slice::<UtxoData>(&value)?.to_vec()),
            None => vacant.insert(vec![]),
        },
    };
    f(value);
    Ok(())
}

impl From<UtxoData> for UtxoEntry {
    fn from(data: UtxoData) -> Self {
        let field = data.field.get();
        UtxoEntry {
            outpoint: OutpointEntry {
                tx_num: data.outpoint.tx_num.get(),
                out_idx: data.outpoint.out_idx.get(),
            },
            value: (field & MASK_VALUE) as i64,
            is_partial_script: (field & MASK_IS_PARTIAL_SCRIPT) != 0,
        }
    }
}

impl From<UtxoEntry> for UtxoData {
    fn from(entry: UtxoEntry) -> Self {
        let mut field = (entry.value as u64) & MASK_VALUE;
        if entry.is_partial_script {
            field |= MASK_IS_PARTIAL_SCRIPT;
        }
        UtxoData {
            outpoint: OutpointData {
                tx_num: entry.outpoint.tx_num.into(),
                out_idx: entry.outpoint.out_idx.into(),
            },
            field: field.into(),
        }
    }
}

impl Ord for UtxoData {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.outpoint.cmp(&other.outpoint)
    }
}

impl PartialOrd for UtxoData {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[cfg(test)]
mod test {
    use crate::{
        input_tx_nums::fetch_input_tx_nums, utxos::UtxoData, BlockHeight, BlockTxs, Db,
        OutpointEntry, PayloadPrefix, TxEntry, TxNum, TxWriter, UtxoEntry, UtxosError,
        UtxosReader, UtxosWriter,
    };
    use bitcoinsuite_core::{
        ecc::PubKey, OutPoint, Script, Sha256d, ShaRmd160, TxInput, TxOutput, UnhashedTx,
    };
    use bitcoinsuite_error::Result;
    use pretty_assertions::{assert_eq, assert_ne};
    use rocksdb::WriteBatch;
    use zerocopy::AsBytes;

    #[test]
    fn test_scripts() -> Result<()> {
        use PayloadPrefix::*;
        bitcoinsuite_error::install()?;
        let tempdir = tempdir::TempDir::new("slp-indexer-rocks--utxos")?;
        let db = Db::open(tempdir.path())?;
        let tx_writer = TxWriter::new(&db)?;
        let utxo_writer = UtxosWriter::new(&db)?;
        let utxo_reader = UtxosReader::new(&db)?;
        let (script1, payload1) = (Script::p2pkh(&ShaRmd160::new([1; 20])), [1; 20]);
        let (script2, payload2) = (Script::p2pkh(&ShaRmd160::new([2; 20])), [2; 20]);
        let (script3, payload3) = (Script::p2sh(&ShaRmd160::new([3; 20])), [3; 20]);
        let (script4, payload4) = (Script::p2sh(&ShaRmd160::new([4; 20])), [4; 20]);
        let (script5, payload5) = (Script::p2pk(&PubKey::new_unchecked([5; 33])), [5; 33]);
        let (script6, payload6) = (Script::p2tr(&PubKey::new_unchecked([6; 33]), None), [6; 33]);
        let (script7, payload7, payload8) = (
            Script::p2tr(&PubKey::new_unchecked([7; 33]), Some([8; 32])),
            [7; 33],
            [8; 32],
        );
        let txs_block1: &[(&[_], &[_])] = &[(&[], &[&script1, &script2])];
        let txs_block2: &[(&[_], &[_])] = &[
            (&[], &[&script1, &script2, &script1, &script1]),
            (&[(0, 0)], &[&script4, &script1]),
            (&[(2, 1)], &[&script5, &script1]),
            (&[(3, 0)], &[&script1, &script3, &script1, &script1]),
        ];
        let txs_block3: &[(&[_], &[_])] = &[
            (&[], &[&script6, &script1]),
            (&[(3, 1), (0, 1)], &[&script7, &script1]),
        ];
        let txs_blocks = &[txs_block1, txs_block2, txs_block3];
        let mut blocks = Vec::new();
        let mut num_txs: TxNum = 0;
        for &txs_block in txs_blocks {
            let mut block_txids = Vec::new();
            let mut block_txs = Vec::new();
            let mut txs = Vec::new();
            let mut block_spent_outputs = Vec::new();
            let first_tx_num = num_txs;
            for (inputs, output_scripts) in txs_block {
                let txid = Sha256d::new([num_txs as u8; 32]);
                block_txids.push(txid.clone());
                block_txs.push(TxEntry {
                    txid,
                    data_pos: 0,
                    tx_size: 0,
                    undo_pos: 0,
                    undo_size: 0,
                    time_first_seen: 0,
                    is_coinbase: false,
                });
                txs.push(UnhashedTx {
                    version: 1,
                    inputs: inputs
                        .iter()
                        .map(|&(tx_num, out_idx)| TxInput {
                            prev_out: OutPoint {
                                txid: Sha256d::new([tx_num as u8; 32]),
                                out_idx,
                            },
                            ..Default::default()
                        })
                        .collect(),
                    outputs: output_scripts
                        .iter()
                        .enumerate()
                        .map(|(out_idx, &script)| TxOutput {
                            value: num_txs as i64 * 100 + out_idx as i64,
                            script: script.clone(),
                        })
                        .collect(),
                    lock_time: 0,
                });
                let mut spent_outputs: Vec<TxOutput> = Vec::new();
                for &(tx_num, out_idx) in inputs.iter() {
                    let output_scripts = txs_blocks
                        .iter()
                        .flat_map(|txs_block| {
                            txs_block.iter().map(|&(_, output_scripts)| output_scripts)
                        })
                        .nth(tx_num as usize)
                        .unwrap();
                    spent_outputs.push(TxOutput {
                        value: tx_num as i64 * 100 + out_idx as i64,
                        script: output_scripts[out_idx as usize].clone(),
                    });
                }
                block_spent_outputs.push(spent_outputs);
                num_txs += 1;
            }
            block_spent_outputs.remove(0);
            blocks.push((
                first_tx_num,
                block_txids,
                txs,
                block_spent_outputs,
                block_txs,
            ));
        }
        let connect_block = |block_height: usize| -> Result<()> {
            let mut batch = WriteBatch::default();
            let input_tx_nums = fetch_input_tx_nums(
                &db,
                blocks[block_height].0,
                |idx| &blocks[block_height].1[idx],
                &blocks[block_height].2,
            )?;
            utxo_writer.insert_block_txs(
                &mut batch,
                blocks[block_height].0,
                |idx| &blocks[block_height].1[idx],
                &blocks[block_height].2,
                |tx_pos, input_idx| &blocks[block_height].3[tx_pos][input_idx],
                &input_tx_nums,
            )?;
            tx_writer.insert_block_txs(
                &mut batch,
                &BlockTxs {
                    txs: blocks[block_height].4.clone(),
                    block_height: block_height as BlockHeight,
                },
            )?;
            db.write_batch(batch)?;
            Ok(())
        };
        let disconnect_block = |block_height: usize| -> Result<()> {
            let mut batch = WriteBatch::default();
            utxo_writer.delete_block_txs(
                &mut batch,
                blocks[block_height].0,
                |idx| &blocks[block_height].1[idx],
                &blocks[block_height].2,
                |tx_pos, input_idx| &blocks[block_height].3[tx_pos][input_idx],
            )?;
            tx_writer.delete_block_txs(&mut batch, block_height as BlockHeight)?;
            db.write_batch(batch)?;
            Ok(())
        };
        {
            check_utxos(&utxo_reader, P2PKH, &payload1, [], false)?;
            check_utxos(&utxo_reader, P2PKH, &payload2, [], false)?;
        }
        {
            // Connect block 0
            connect_block(0)?;
            check_utxos(&utxo_reader, P2PKH, &payload1, [(0, 0)], false)?;
            check_utxos(&utxo_reader, P2PKH, &payload2, [(0, 1)], false)?;
        }
        {
            // Connect block 1
            connect_block(1)?;
            check_utxos(
                &utxo_reader,
                P2PKH,
                &payload1,
                [(1, 0), (1, 2), (1, 3), (3, 1), (4, 0), (4, 2), (4, 3)],
                false,
            )?;
            check_utxos(&utxo_reader, P2PKH, &payload2, [(0, 1), (1, 1)], false)?;
            check_utxos(&utxo_reader, P2SH, &payload3, [(4, 1)], false)?;
            check_utxos(&utxo_reader, P2SH, &payload4, [(2, 0)], false)?;
            check_utxos(&utxo_reader, P2PK, &payload5, [], false)?;
        }
        {
            // Disconnect block 1
            disconnect_block(1)?;
            check_utxos(&utxo_reader, P2PKH, &payload1, [(0, 0)], false)?;
            check_utxos(&utxo_reader, P2PKH, &payload2, [(0, 1)], false)?;
            check_utxos(&utxo_reader, P2SH, &payload3, [], false)?;
            check_utxos(&utxo_reader, P2SH, &payload4, [], false)?;
            check_utxos(&utxo_reader, P2PK, &payload5, [], false)?;
        }
        {
            // Disconnect block 0
            disconnect_block(0)?;
            check_utxos(&utxo_reader, P2PKH, &payload1, [], false)?;
            check_utxos(&utxo_reader, P2PKH, &payload2, [], false)?;
        }
        {
            // Connect block 0, 1, 2
            connect_block(0)?;
            connect_block(1)?;
            connect_block(2)?;
            check_utxos(
                &utxo_reader,
                P2PKH,
                &payload1,
                [
                    (1, 0),
                    (1, 2),
                    (1, 3),
                    (4, 0),
                    (4, 2),
                    (4, 3),
                    (5, 1),
                    (6, 1),
                ],
                false,
            )?;
            check_utxos(&utxo_reader, P2PKH, &payload2, [(1, 1)], false)?;
            check_utxos(&utxo_reader, P2SH, &payload3, [(4, 1)], false)?;
            check_utxos(&utxo_reader, P2SH, &payload4, [(2, 0)], false)?;
            check_utxos(&utxo_reader, P2PK, &payload5, [], false)?;
            check_utxos(&utxo_reader, P2TRCommitment, &payload6, [(5, 0)], false)?;
            check_utxos(&utxo_reader, P2TRCommitment, &payload7, [(6, 0)], true)?;
            check_utxos(&utxo_reader, P2TRState, &payload8, [(6, 0)], true)?;
        }
        {
            // Disconnect block 2
            disconnect_block(2)?;
            check_utxos(&utxo_reader, P2PKH, &payload2, [(0, 1), (1, 1)], false)?;
            check_utxos(&utxo_reader, P2SH, &payload3, [(4, 1)], false)?;
            check_utxos(&utxo_reader, P2SH, &payload4, [(2, 0)], false)?;
            check_utxos(&utxo_reader, P2PK, &payload5, [], false)?;
            check_utxos(&utxo_reader, P2TRCommitment, &payload6, [], false)?;
            check_utxos(&utxo_reader, P2TRCommitment, &payload7, [], true)?;
            check_utxos(&utxo_reader, P2TRState, &payload8, [], true)?;
        }
        Ok(())
    }

    fn check_utxos<const N: usize>(
        utxo_reader: &UtxosReader,
        prefix: PayloadPrefix,
        payload_body: &[u8],
        expected_txs: [(TxNum, u32); N],
        is_partial_script: bool,
    ) -> Result<()> {
        assert_eq!(
            utxo_reader.utxos(prefix, payload_body)?,
            expected_txs
                .into_iter()
                .map(|(tx_num, out_idx)| UtxoEntry {
                    outpoint: OutpointEntry { tx_num, out_idx },
                    value: tx_num as i64 * 100 + out_idx as i64,
                    is_partial_script,
                })
                .collect::<Vec<_>>(),
        );
        let script_payload = [[prefix as u8].as_ref(), payload_body].concat();
        let value = match utxo_reader.db.get(utxo_reader.cf_utxos, &script_payload)? {
            Some(value) => value,
            None => {
                assert_eq!(N, 0);
                return Ok(());
            }
        };
        let entry_data = expected_txs
            .into_iter()
            .map(|(tx_num, out_idx)| {
                UtxoData::from(UtxoEntry {
                    outpoint: OutpointEntry { tx_num, out_idx },
                    value: tx_num as i64 * 100 + out_idx as i64,
                    is_partial_script,
                })
            })
            .collect::<Vec<_>>();
        assert_eq!(value.as_ref(), entry_data.as_bytes());
        assert_ne!(value.as_ref(), &[]);
        Ok(())
    }

    #[test]
    fn test_split_marker_exempt() -> Result<()> {
        use crate::{split_marker_tx_output, SPLIT_MARKER_PKH, SPLIT_MARKER_SCRIPT};
        use bitcoinsuite_core::BitcoinCode;
        use PayloadPrefix::*;

        bitcoinsuite_error::install()?;
        let tempdir = tempdir::TempDir::new("slp-indexer-rocks--utxos-split-marker")?;
        let db = Db::open(tempdir.path())?;
        let tx_writer = TxWriter::new(&db)?;
        let utxo_writer = UtxosWriter::new(&db)?;
        let utxo_reader = UtxosReader::new(&db)?;

        let (script1, payload1) = (Script::p2pkh(&ShaRmd160::new([1; 20])), [1; 20]);
        let (script2, payload2) = (Script::p2pkh(&ShaRmd160::new([2; 20])), [2; 20]);
        let marker_key = [[P2PKH as u8].as_ref(), &SPLIT_MARKER_PKH].concat();

        let coinbase_input = || TxInput {
            prev_out: OutPoint {
                txid: Sha256d::new([0; 32]),
                out_idx: 0xffff_ffff,
            },
            ..Default::default()
        };
        let make_tx_entry = |txid: Sha256d, is_coinbase: bool| TxEntry {
            txid,
            data_pos: 0,
            tx_size: 0,
            undo_pos: 0,
            undo_size: 0,
            time_first_seen: 0,
            is_coinbase,
        };

        // Block 0: coinbase creating a spendable P2PKH output
        let txid0 = Sha256d::new([10; 32]);
        let tx0 = UnhashedTx {
            version: 1,
            inputs: vec![coinbase_input()],
            outputs: vec![TxOutput {
                value: 100_000,
                script: script1.clone(),
            }],
            lock_time: 0,
        };

        // Block 1: coinbase + non-coinbase tx carrying the ADR 004 split marker
        let txid1_cb = Sha256d::new([11; 32]);
        let tx1_cb = UnhashedTx {
            version: 1,
            inputs: vec![coinbase_input()],
            outputs: vec![TxOutput {
                value: 260_000_000,
                script: script1.clone(),
            }],
            lock_time: 0,
        };
        let txid1 = Sha256d::new([12; 32]);
        let tx1 = UnhashedTx {
            version: 1,
            inputs: vec![TxInput {
                prev_out: OutPoint {
                    txid: txid0.clone(),
                    out_idx: 0,
                },
                ..Default::default()
            }],
            outputs: vec![
                TxOutput {
                    value: 99_000,
                    script: script2.clone(),
                },
                split_marker_tx_output(),
            ],
            lock_time: 0,
        };

        // Raw wire round-trip preserves the -2 marker output verbatim
        let mut raw_tx1 = tx1.ser();
        let deser_tx1 = UnhashedTx::deser(&mut raw_tx1)?;
        assert_eq!(deser_tx1, tx1);
        assert_eq!(deser_tx1.outputs[1], split_marker_tx_output());

        // Block 2: coinbase + second marker tx spending tx1:0
        let txid2_cb = Sha256d::new([13; 32]);
        let tx2_cb = UnhashedTx {
            version: 1,
            inputs: vec![coinbase_input()],
            outputs: vec![TxOutput {
                value: 260_000_000,
                script: script1.clone(),
            }],
            lock_time: 0,
        };
        let txid2 = Sha256d::new([14; 32]);
        let tx2 = UnhashedTx {
            version: 1,
            inputs: vec![TxInput {
                prev_out: OutPoint {
                    txid: txid1.clone(),
                    out_idx: 0,
                },
                ..Default::default()
            }],
            outputs: vec![
                TxOutput {
                    value: 98_000,
                    script: script1.clone(),
                },
                split_marker_tx_output(),
            ],
            lock_time: 0,
        };

        // Connect block 0
        {
            let mut batch = WriteBatch::default();
            let block_txids = [txid0.clone()];
            let block_txs = [tx0.clone()];
            let input_tx_nums = fetch_input_tx_nums(&db, 0, |i| &block_txids[i], &block_txs)?;
            utxo_writer.insert_block_txs(
                &mut batch,
                0,
                |i| &block_txids[i],
                &block_txs,
                |_, _| unreachable!(),
                &input_tx_nums,
            )?;
            tx_writer.insert_block_txs(
                &mut batch,
                &BlockTxs {
                    txs: vec![make_tx_entry(txid0.clone(), true)],
                    block_height: 0,
                },
            )?;
            db.write_batch(batch)?;
        }

        // Connect block 1 (marker tx)
        let spent1 = [vec![TxOutput {
            value: 100_000,
            script: script1.clone(),
        }]];
        let block1_txids = [txid1_cb.clone(), txid1.clone()];
        let block1_txs = [tx1_cb.clone(), tx1.clone()];
        {
            let mut batch = WriteBatch::default();
            let input_tx_nums = fetch_input_tx_nums(&db, 1, |i| &block1_txids[i], &block1_txs)?;
            utxo_writer.insert_block_txs(
                &mut batch,
                1,
                |i| &block1_txids[i],
                &block1_txs,
                |tx_pos, input_idx| &spent1[tx_pos][input_idx],
                &input_tx_nums,
            )?;
            tx_writer.insert_block_txs(
                &mut batch,
                &BlockTxs {
                    txs: vec![
                        make_tx_entry(txid1_cb.clone(), true),
                        make_tx_entry(txid1.clone(), false),
                    ],
                    block_height: 1,
                },
            )?;
            db.write_batch(batch)?;
        }

        // Zero UTXOs and zero CF_UTXOS key for marker payload
        assert_eq!(utxo_reader.utxos(P2PKH, &SPLIT_MARKER_PKH)?, vec![]);
        assert!(utxo_reader
            .db
            .get(utxo_reader.cf_utxos, &marker_key)?
            .is_none());
        // Normal outputs are indexed normally
        assert_eq!(
            utxo_reader.utxos(P2PKH, &payload2)?,
            vec![UtxoEntry {
                outpoint: OutpointEntry {
                    tx_num: 2,
                    out_idx: 0,
                },
                value: 99_000,
                is_partial_script: false,
            }]
        );
        assert_eq!(
            utxo_reader.utxos(P2PKH, &payload1)?,
            vec![UtxoEntry {
                outpoint: OutpointEntry {
                    tx_num: 1,
                    out_idx: 0,
                },
                value: 260_000_000,
                is_partial_script: false,
            }]
        );

        // Connect block 2 (second marker tx)
        let spent2 = [vec![TxOutput {
            value: 99_000,
            script: script2.clone(),
        }]];
        let block2_txids = [txid2_cb.clone(), txid2.clone()];
        let block2_txs = [tx2_cb.clone(), tx2.clone()];
        {
            let mut batch = WriteBatch::default();
            let input_tx_nums = fetch_input_tx_nums(&db, 3, |i| &block2_txids[i], &block2_txs)?;
            utxo_writer.insert_block_txs(
                &mut batch,
                3,
                |i| &block2_txids[i],
                &block2_txs,
                |tx_pos, input_idx| &spent2[tx_pos][input_idx],
                &input_tx_nums,
            )?;
            tx_writer.insert_block_txs(
                &mut batch,
                &BlockTxs {
                    txs: vec![
                        make_tx_entry(txid2_cb.clone(), true),
                        make_tx_entry(txid2.clone(), false),
                    ],
                    block_height: 2,
                },
            )?;
            db.write_batch(batch)?;
        }

        assert_eq!(utxo_reader.utxos(P2PKH, &SPLIT_MARKER_PKH)?, vec![]);
        assert!(utxo_reader
            .db
            .get(utxo_reader.cf_utxos, &marker_key)?
            .is_none());
        assert_eq!(utxo_reader.utxos(P2PKH, &payload2)?, vec![]);
        assert_eq!(
            utxo_reader.utxos(P2PKH, &payload1)?,
            vec![
                UtxoEntry {
                    outpoint: OutpointEntry {
                        tx_num: 1,
                        out_idx: 0,
                    },
                    value: 260_000_000,
                    is_partial_script: false,
                },
                UtxoEntry {
                    outpoint: OutpointEntry {
                        tx_num: 3,
                        out_idx: 0,
                    },
                    value: 260_000_000,
                    is_partial_script: false,
                },
                UtxoEntry {
                    outpoint: OutpointEntry {
                        tx_num: 4,
                        out_idx: 0,
                    },
                    value: 98_000,
                    is_partial_script: false,
                },
            ]
        );

        // Connect block 3: pins lotusd's coin rule (ADR 004) for the crafted
        // pre-gate shapes. The coinbase carries a -2 marker-script output in
        // a NON-last position and the normal tx carries one too; both must be
        // exempt from indexing (lotusd's AddCoin skips them regardless of
        // position or coinbase status). A marker-script output with any other
        // value (a squatted coin) must stay visible in the UTXO set.
        let txid3_cb = Sha256d::new([15; 32]);
        let tx3_cb = UnhashedTx {
            version: 1,
            inputs: vec![coinbase_input()],
            outputs: vec![
                // Marker output in a NON-last position inside a coinbase:
                // exempt from indexing like every other -2 marker output.
                split_marker_tx_output(),
                TxOutput {
                    value: 260_000_000,
                    script: script1.clone(),
                },
            ],
            lock_time: 0,
        };
        let txid3 = Sha256d::new([16; 32]);
        let marker_squat_output = TxOutput {
            value: 1_234,
            script: Script::from_slice(&SPLIT_MARKER_SCRIPT),
        };
        let tx3 = UnhashedTx {
            version: 1,
            inputs: vec![TxInput {
                prev_out: OutPoint {
                    txid: txid2.clone(),
                    out_idx: 0,
                },
                ..Default::default()
            }],
            outputs: vec![
                // Marker output in a NON-last position: exempt from indexing.
                split_marker_tx_output(),
                TxOutput {
                    value: 97_000,
                    script: script2.clone(),
                },
                // Marker script with a non-(-2) value: squatted coin that
                // must stay visible in the UTXO set.
                marker_squat_output.clone(),
            ],
            lock_time: 0,
        };
        let spent3 = [vec![TxOutput {
            value: 98_000,
            script: script1.clone(),
        }]];
        let block3_txids = [txid3_cb.clone(), txid3.clone()];
        let block3_txs = [tx3_cb.clone(), tx3.clone()];
        {
            let mut batch = WriteBatch::default();
            let input_tx_nums = fetch_input_tx_nums(&db, 5, |i| &block3_txids[i], &block3_txs)?;
            utxo_writer.insert_block_txs(
                &mut batch,
                5,
                |i| &block3_txids[i],
                &block3_txs,
                |tx_pos, input_idx| &spent3[tx_pos][input_idx],
                &input_tx_nums,
            )?;
            tx_writer.insert_block_txs(
                &mut batch,
                &BlockTxs {
                    txs: vec![
                        make_tx_entry(txid3_cb.clone(), true),
                        make_tx_entry(txid3.clone(), false),
                    ],
                    block_height: 3,
                },
            )?;
            db.write_batch(batch)?;
        }

        // Neither crafted marker shape created a UTXO for the marker payload;
        // the squatted marker-script coin is indexed with its true value
        assert_eq!(
            utxo_reader.utxos(P2PKH, &SPLIT_MARKER_PKH)?,
            vec![UtxoEntry {
                outpoint: OutpointEntry {
                    tx_num: 6,
                    out_idx: 2,
                },
                value: 1_234,
                is_partial_script: false,
            }]
        );
        assert_eq!(utxo_reader.utxos(P2PKH, &payload2)?, vec![UtxoEntry {
            outpoint: OutpointEntry {
                tx_num: 6,
                out_idx: 1,
            },
            value: 97_000,
            is_partial_script: false,
        }]);
        assert_eq!(
            utxo_reader.utxos(P2PKH, &payload1)?,
            vec![
                UtxoEntry {
                    outpoint: OutpointEntry {
                        tx_num: 1,
                        out_idx: 0,
                    },
                    value: 260_000_000,
                    is_partial_script: false,
                },
                UtxoEntry {
                    outpoint: OutpointEntry {
                        tx_num: 3,
                        out_idx: 0,
                    },
                    value: 260_000_000,
                    is_partial_script: false,
                },
                UtxoEntry {
                    outpoint: OutpointEntry {
                        tx_num: 5,
                        out_idx: 1,
                    },
                    value: 260_000_000,
                    is_partial_script: false,
                },
            ]
        );

        // Disconnect block 3: the exemption is symmetric, so the crafted
        // marker outputs are also skipped on undo and the squatted coin is
        // removed cleanly
        {
            let mut batch = WriteBatch::default();
            utxo_writer.delete_block_txs(
                &mut batch,
                5,
                |i| &block3_txids[i],
                &block3_txs,
                |tx_pos, input_idx| &spent3[tx_pos][input_idx],
            )?;
            tx_writer.delete_block_txs(&mut batch, 3)?;
            db.write_batch(batch)?;
        }
        assert_eq!(utxo_reader.utxos(P2PKH, &SPLIT_MARKER_PKH)?, vec![]);
        // payload2 is empty: tx1's script2 output was spent by tx2 in block 2
        // and only returns when block 2 itself is disconnected below
        assert_eq!(utxo_reader.utxos(P2PKH, &payload2)?, vec![]);
        assert_eq!(
            utxo_reader.utxos(P2PKH, &payload1)?,
            vec![
                UtxoEntry {
                    outpoint: OutpointEntry {
                        tx_num: 1,
                        out_idx: 0,
                    },
                    value: 260_000_000,
                    is_partial_script: false,
                },
                UtxoEntry {
                    outpoint: OutpointEntry {
                        tx_num: 3,
                        out_idx: 0,
                    },
                    value: 260_000_000,
                    is_partial_script: false,
                },
                UtxoEntry {
                    outpoint: OutpointEntry {
                        tx_num: 4,
                        out_idx: 0,
                    },
                    value: 98_000,
                    is_partial_script: false,
                },
            ]
        );

        // Disconnect block 2
        {
            let mut batch = WriteBatch::default();
            utxo_writer.delete_block_txs(
                &mut batch,
                3,
                |i| &block2_txids[i],
                &block2_txs,
                |tx_pos, input_idx| &spent2[tx_pos][input_idx],
            )?;
            tx_writer.delete_block_txs(&mut batch, 2)?;
            db.write_batch(batch)?;
        }
        assert_eq!(utxo_reader.utxos(P2PKH, &SPLIT_MARKER_PKH)?, vec![]);
        assert!(utxo_reader
            .db
            .get(utxo_reader.cf_utxos, &marker_key)?
            .is_none());
        assert_eq!(
            utxo_reader.utxos(P2PKH, &payload2)?,
            vec![UtxoEntry {
                outpoint: OutpointEntry {
                    tx_num: 2,
                    out_idx: 0,
                },
                value: 99_000,
                is_partial_script: false,
            }]
        );

        // Disconnect block 1
        {
            let mut batch = WriteBatch::default();
            utxo_writer.delete_block_txs(
                &mut batch,
                1,
                |i| &block1_txids[i],
                &block1_txs,
                |tx_pos, input_idx| &spent1[tx_pos][input_idx],
            )?;
            tx_writer.delete_block_txs(&mut batch, 1)?;
            db.write_batch(batch)?;
        }
        assert_eq!(utxo_reader.utxos(P2PKH, &SPLIT_MARKER_PKH)?, vec![]);
        assert!(utxo_reader
            .db
            .get(utxo_reader.cf_utxos, &marker_key)?
            .is_none());
        assert_eq!(utxo_reader.utxos(P2PKH, &payload2)?, vec![]);
        assert_eq!(
            utxo_reader.utxos(P2PKH, &payload1)?,
            vec![UtxoEntry {
                outpoint: OutpointEntry {
                    tx_num: 0,
                    out_idx: 0,
                },
                value: 100_000,
                is_partial_script: false,
            }]
        );

        Ok(())
    }

    #[test]
    fn test_delete_block_txs_rejects_marker_spent_output() -> Result<()> {
        use crate::{split_marker_tx_output, SPLIT_MARKER_PKH};
        use PayloadPrefix::*;

        bitcoinsuite_error::install()?;
        let tempdir = tempdir::TempDir::new("slp-indexer-rocks--utxos-marker-spent-guard")?;
        let db = Db::open(tempdir.path())?;
        let utxo_writer = UtxosWriter::new(&db)?;
        let utxo_reader = UtxosReader::new(&db)?;
        let marker_key = [[P2PKH as u8].as_ref(), &SPLIT_MARKER_PKH].concat();

        // Block: coinbase + tx spending the split marker outpoint. The spent
        // marker output (as it would appear in block undo data) is handed to
        // the writer via `block_spent_output_fn`. The marker prev_out txid is
        // deliberately absent from the block and DB, proving the guard fires
        // before any txid lookup or UTXO mutation.
        let marker_prev_out = OutPoint {
            txid: Sha256d::new([20; 32]),
            out_idx: 1,
        };
        let coinbase_tx = UnhashedTx {
            version: 1,
            inputs: vec![TxInput {
                prev_out: OutPoint {
                    txid: Sha256d::new([0; 32]),
                    out_idx: 0xffff_ffff,
                },
                ..Default::default()
            }],
            outputs: vec![TxOutput {
                value: 260_000_000,
                script: Script::p2pkh(&ShaRmd160::new([1; 20])),
            }],
            lock_time: 0,
        };
        let spend_tx = UnhashedTx {
            version: 1,
            inputs: vec![TxInput {
                prev_out: marker_prev_out.clone(),
                ..Default::default()
            }],
            outputs: vec![TxOutput {
                value: 1_000,
                script: Script::p2pkh(&ShaRmd160::new([9; 20])),
            }],
            lock_time: 0,
        };
        let block_txids = [Sha256d::new([21; 32]), Sha256d::new([22; 32])];
        let block_txs = [coinbase_tx, spend_tx];
        let spent_outputs = [vec![split_marker_tx_output()]];
        let expected_err = UtxosError::InconsistentDbSpentSplitMarker(marker_prev_out.clone());

        // Disconnect/undo path: `delete_block_txs` must hard-error on the
        // spent marker output and write zero CF_UTXOS rows for the marker
        // payload
        {
            let mut batch = WriteBatch::default();
            let result = utxo_writer.delete_block_txs(
                &mut batch,
                1,
                |i| &block_txids[i],
                &block_txs,
                |tx_pos, input_idx| &spent_outputs[tx_pos][input_idx],
            );
            assert_eq!(
                result.unwrap_err().downcast_ref::<UtxosError>(),
                Some(&expected_err)
            );
            db.write_batch(batch)?;
            assert!(utxo_reader
                .db
                .get(utxo_reader.cf_utxos, &marker_key)?
                .is_none());
            assert_eq!(utxo_reader.utxos(P2PKH, &SPLIT_MARKER_PKH)?, vec![]);
        }

        // Connect/spend-deletion path: `insert_block_txs` must hard-error the
        // same way. The spent tx_num is irrelevant; the guard fires before it
        // is used.
        {
            let mut batch = WriteBatch::default();
            let input_tx_nums = [vec![7u64]];
            let result = utxo_writer.insert_block_txs(
                &mut batch,
                1,
                |i| &block_txids[i],
                &block_txs,
                |tx_pos, input_idx| &spent_outputs[tx_pos][input_idx],
                &input_tx_nums,
            );
            assert_eq!(
                result.unwrap_err().downcast_ref::<UtxosError>(),
                Some(&expected_err)
            );
            db.write_batch(batch)?;
            assert!(utxo_reader
                .db
                .get(utxo_reader.cf_utxos, &marker_key)?
                .is_none());
            assert_eq!(utxo_reader.utxos(P2PKH, &SPLIT_MARKER_PKH)?, vec![]);
        }
        Ok(())
    }
}
