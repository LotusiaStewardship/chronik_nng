use bitcoinsuite_core::{TxOutput, UnhashedTx};
use bitcoinsuite_error::Result;
use byteorder::LE;
use rocksdb::{ColumnFamilyDescriptor, Options, WriteBatch};
use zerocopy::{AsBytes, FromBytes, Unaligned, I64, U64};

use crate::{
    data::interpret, is_coinbase_tx, is_split_marker_tx_output, Block, BlockHeight, BlockHeightZC,
    BlockTxs, Db, CF,
};

pub const CF_BLOCK_STATS: &str = "block_stats";

pub struct BlockStatsWriter<'a> {
    cf_block_stats: &'a CF,
}

pub struct BlockStatsReader<'a> {
    db: &'a Db,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct BlockStats {
    /// Block size of this block in bytes (including headers etc.)
    pub block_size: u64,
    /// Number of txs in this block
    pub num_txs: u64,
    /// Total number of tx inputs in block (including coinbase)
    pub num_inputs: u64,
    /// Total number of tx output in block (including coinbase)
    pub num_outputs: u64,
    /// Total number of satoshis spent by tx inputs
    pub sum_input_sats: i64,
    /// Block reward for this block
    pub sum_coinbase_output_sats: i64,
    /// Total number of satoshis in non-coinbase tx outputs
    pub sum_normal_output_sats: i64,
    /// Total number of satoshis burned using OP_RETURN
    pub sum_burned_sats: i64,
}

#[derive(Debug, Clone, FromBytes, AsBytes, Unaligned)]
#[repr(C)]
struct BlockStatsData {
    block_size: U64<LE>,
    num_txs: U64<LE>,
    num_inputs: U64<LE>,
    num_outputs: U64<LE>,
    sum_input_sats: I64<LE>,
    sum_normal_output_sats: I64<LE>,
    sum_coinbase_output_sats: I64<LE>,
    sum_burned_sats: I64<LE>,
}

impl<'a> BlockStatsWriter<'a> {
    pub fn add_cfs(columns: &mut Vec<ColumnFamilyDescriptor>) {
        columns.push(ColumnFamilyDescriptor::new(
            CF_BLOCK_STATS,
            Options::default(),
        ));
    }

    pub fn new(db: &'a Db) -> Result<Self> {
        let cf_block_stats = db.cf(CF_BLOCK_STATS)?;
        Ok(BlockStatsWriter { cf_block_stats })
    }

    pub fn insert_block_txs<'b>(
        &self,
        batch: &mut WriteBatch,
        block: &Block,
        txs: &[UnhashedTx],
        block_txs: &BlockTxs,
        block_spent_output_fn: impl Fn(/*tx_pos:*/ usize, /*out_idx:*/ usize) -> &'b TxOutput,
    ) -> Result<()> {
        let mut num_inputs = 0;
        let mut num_outputs = 0;
        let mut sum_input_sats = 0;
        let mut sum_normal_output_sats = 0;
        let mut sum_coinbase_output_sats = 0;
        let mut sum_burned_sats = 0;
        for (tx_idx, tx) in txs.iter().enumerate() {
            let is_coinbase = tx_idx == 0 || is_coinbase_tx(tx);
            // Exclude every ADR 004 split marker output (-2 sats and marker
            // script, position-agnostic, like lotusd's coin rule in coins.cpp
            // AddCoin) from satoshi sums so sum_normal_output_sats and implied
            // fees stay accurate. num_outputs still counts all wire outputs
            // (consistent with OP_RETURN outputs and the outputs returned in
            // proto::Block).
            sum_burned_sats += tx
                .outputs
                .iter()
                .filter(|output| {
                    !is_split_marker_tx_output(output) && output.script.is_opreturn()
                })
                .map(|output| output.value)
                .sum::<i64>();
            let tx_output_sats = tx
                .outputs
                .iter()
                .filter(|output| !is_split_marker_tx_output(output))
                .map(|output| output.value)
                .sum::<i64>();
            if is_coinbase {
                sum_coinbase_output_sats += tx_output_sats;
            } else {
                sum_normal_output_sats += tx_output_sats;
            }
            num_inputs += tx.inputs.len();
            num_outputs += tx.outputs.len();
        }
        for (tx_pos, tx) in txs.iter().skip(1).enumerate() {
            sum_input_sats += (0..tx.inputs.len())
                .map(|input_idx| block_spent_output_fn(tx_pos, input_idx).value)
                .sum::<i64>();
        }
        let block_intro_size = block_txs.txs[0].data_pos - block.data_pos;
        let sum_tx_size = block_txs
            .txs
            .iter()
            .map(|tx| tx.tx_size as u64)
            .sum::<u64>();
        let block_size = block_intro_size as u64 + sum_tx_size;
        let block_stats_data = BlockStatsData {
            block_size: U64::new(block_size),
            num_txs: U64::new(txs.len() as u64),
            num_inputs: U64::new(num_inputs as u64),
            num_outputs: U64::new(num_outputs as u64),
            sum_input_sats: I64::new(sum_input_sats),
            sum_normal_output_sats: I64::new(sum_normal_output_sats),
            sum_coinbase_output_sats: I64::new(sum_coinbase_output_sats),
            sum_burned_sats: I64::new(sum_burned_sats),
        };
        let block_height = BlockHeightZC::new(block.height);
        batch.put_cf(
            self.cf_block_stats,
            block_height.as_bytes(),
            block_stats_data.as_bytes(),
        );
        Ok(())
    }

    pub fn delete_by_height(&self, batch: &mut WriteBatch, height: BlockHeight) -> Result<()> {
        let height = BlockHeightZC::new(height);
        batch.delete_cf(self.cf_block_stats, height.as_bytes());
        Ok(())
    }
}

impl<'a> BlockStatsReader<'a> {
    pub fn new(db: &'a Db) -> Result<Self> {
        db.cf(CF_BLOCK_STATS)?;
        Ok(BlockStatsReader { db })
    }

    pub fn by_height(&self, block_height: BlockHeight) -> Result<Option<BlockStats>> {
        let block_height = BlockHeightZC::new(block_height);
        let block_stats = match self
            .db
            .get(self.cf_block_stats(), block_height.as_bytes())?
        {
            Some(block_stats) => block_stats,
            None => return Ok(None),
        };
        let block_stats = interpret::<BlockStatsData>(&block_stats)?;
        Ok(Some(BlockStats {
            block_size: block_stats.block_size.get(),
            num_txs: block_stats.num_txs.get(),
            num_inputs: block_stats.num_inputs.get(),
            num_outputs: block_stats.num_outputs.get(),
            sum_input_sats: block_stats.sum_input_sats.get(),
            sum_coinbase_output_sats: block_stats.sum_coinbase_output_sats.get(),
            sum_normal_output_sats: block_stats.sum_normal_output_sats.get(),
            sum_burned_sats: block_stats.sum_burned_sats.get(),
        }))
    }

    fn cf_block_stats(&self) -> &CF {
        self.db.cf(CF_BLOCK_STATS).unwrap()
    }
}

#[cfg(test)]
mod tests {
    use bitcoinsuite_core::{OutPoint, Script, Sha256d, ShaRmd160, TxInput, TxOutput, UnhashedTx};
    use bitcoinsuite_error::Result;
    use pretty_assertions::assert_eq;
    use rocksdb::WriteBatch;

    use crate::{
        split_marker_tx_output, Block, BlockHeight, BlockStats, BlockStatsReader,
        BlockStatsWriter, BlockTxs, Db, TxEntry, SPLIT_MARKER_SCRIPT,
    };

    #[test]
    fn test_block_stats_split_marker_exempt() -> Result<()> {
        bitcoinsuite_error::install()?;
        let tempdir = tempdir::TempDir::new("slp-indexer-rocks--block-stats-split-marker")?;
        let db = Db::open(tempdir.path())?;
        let writer = BlockStatsWriter::new(&db)?;
        let reader = BlockStatsReader::new(&db)?;

        let script1 = Script::p2pkh(&ShaRmd160::new([1; 20]));
        let script2 = Script::p2pkh(&ShaRmd160::new([2; 20]));

        let coinbase = UnhashedTx {
            version: 1,
            inputs: vec![TxInput {
                prev_out: OutPoint {
                    txid: Sha256d::new([0; 32]),
                    out_idx: 0xffff_ffff,
                },
                ..Default::default()
            }],
            outputs: vec![
                // Marker output in a NON-last position inside the coinbase:
                // exempt from the satoshi sums like every other -2 marker
                // output (lotusd's coin rule, ADR 004).
                split_marker_tx_output(),
                TxOutput {
                    value: 0,
                    script: Script::opreturn(&[b"coinbase"]),
                },
                TxOutput {
                    value: 260_000_000,
                    script: script1.clone(),
                },
            ],
            lock_time: 0,
        };
        let tx1 = UnhashedTx {
            version: 1,
            inputs: vec![TxInput {
                prev_out: OutPoint {
                    txid: Sha256d::new([1; 32]),
                    out_idx: 0,
                },
                ..Default::default()
            }],
            outputs: vec![
                TxOutput {
                    value: 90_000,
                    script: script1.clone(),
                },
                TxOutput {
                    value: 5_000,
                    script: Script::opreturn(&[b"burn"]),
                },
                split_marker_tx_output(),
            ],
            lock_time: 0,
        };
        let tx2 = UnhashedTx {
            version: 1,
            inputs: vec![TxInput {
                prev_out: OutPoint {
                    txid: Sha256d::new([2; 32]),
                    out_idx: 0,
                },
                ..Default::default()
            }],
            outputs: vec![
                TxOutput {
                    value: 48_000,
                    script: script2,
                },
                split_marker_tx_output(),
            ],
            lock_time: 0,
        };
        // Third tx pins lotusd's coin rule (ADR 004) for crafted pre-gate
        // shapes: a -2 marker-script output in a NON-last position is
        // exempt from the sums, while a marker-script output with any other
        // value (a squatted coin) counts as a normal output.
        let tx3 = UnhashedTx {
            version: 1,
            inputs: vec![TxInput {
                prev_out: OutPoint {
                    txid: Sha256d::new([3; 32]),
                    out_idx: 0,
                },
                ..Default::default()
            }],
            outputs: vec![
                // Marker output in a NON-last position: excluded from sums.
                split_marker_tx_output(),
                TxOutput {
                    value: 1_000,
                    script: Script::opreturn(&[b"burn"]),
                },
                // Marker script with a non-(-2) value: counted normally.
                TxOutput {
                    value: 500,
                    script: Script::from_slice(&SPLIT_MARKER_SCRIPT),
                },
            ],
            lock_time: 0,
        };
        let txs = vec![coinbase, tx1, tx2, tx3];
        let spent_outputs = [
            vec![TxOutput {
                value: 100_000,
                script: script1.clone(),
            }],
            vec![TxOutput {
                value: 50_000,
                script: script1.clone(),
            }],
            vec![TxOutput {
                value: 40_000,
                script: script1,
            }],
        ];
        let block = Block {
            hash: Sha256d::new([9; 32]),
            prev_hash: Sha256d::new([8; 32]),
            height: 1,
            n_bits: 0x1d00ffff,
            timestamp: 1_796_849_400,
            file_num: 0,
            data_pos: 100,
        };
        let block_txs = BlockTxs {
            block_height: 1,
            txs: vec![
                TxEntry {
                    txid: Sha256d::new([10; 32]),
                    data_pos: 180,
                    tx_size: 120,
                    is_coinbase: true,
                    ..Default::default()
                },
                TxEntry {
                    txid: Sha256d::new([11; 32]),
                    data_pos: 300,
                    tx_size: 250,
                    is_coinbase: false,
                    ..Default::default()
                },
                TxEntry {
                    txid: Sha256d::new([12; 32]),
                    data_pos: 550,
                    tx_size: 220,
                    is_coinbase: false,
                    ..Default::default()
                },
                TxEntry {
                    txid: Sha256d::new([13; 32]),
                    data_pos: 770,
                    tx_size: 210,
                    is_coinbase: false,
                    ..Default::default()
                },
            ],
        };

        let mut batch = WriteBatch::default();
        writer.insert_block_txs(&mut batch, &block, &txs, &block_txs, |tx_pos, input_idx| {
            &spent_outputs[tx_pos][input_idx]
        })?;
        db.write_batch(batch)?;

        assert_eq!(
            reader.by_height(1)?,
            Some(BlockStats {
                block_size: 80 + 120 + 250 + 220 + 210,
                num_txs: 4,
                num_inputs: 4,
                num_outputs: 11,
                sum_input_sats: 190_000,
                sum_coinbase_output_sats: 260_000_000,
                sum_normal_output_sats: 144_500,
                sum_burned_sats: 6_000,
            })
        );

        let mut batch = WriteBatch::default();
        writer.delete_by_height(&mut batch, 1)?;
        db.write_batch(batch)?;
        assert_eq!(reader.by_height(1)?, None);

        Ok(())
    }

    #[test]
    fn test_block_stats_split_marker_paired_delta() -> Result<()> {
        // Two blocks identical except that the second carries one extra
        // trailing split marker output on its single normal tx. The marker
        // must not change any satoshi sum: only num_outputs grows by +1 per
        // marker tx, and the implied fee stays the true fee.
        bitcoinsuite_error::install()?;
        let tempdir = tempdir::TempDir::new("slp-indexer-rocks--block-stats-marker-delta")?;
        let db = Db::open(tempdir.path())?;
        let writer = BlockStatsWriter::new(&db)?;
        let reader = BlockStatsReader::new(&db)?;

        let script1 = Script::p2pkh(&ShaRmd160::new([1; 20]));
        let script2 = Script::p2pkh(&ShaRmd160::new([2; 20]));

        let make_coinbase = || -> UnhashedTx {
            UnhashedTx {
                version: 1,
                inputs: vec![TxInput {
                    prev_out: OutPoint {
                        txid: Sha256d::new([0; 32]),
                        out_idx: 0xffff_ffff,
                    },
                    ..Default::default()
                }],
                outputs: vec![
                    TxOutput {
                        value: 0,
                        script: Script::opreturn(&[b"coinbase"]),
                    },
                    TxOutput {
                        value: 260_000_000,
                        script: script1.clone(),
                    },
                ],
                lock_time: 0,
            }
        };
        let spent_output = TxOutput {
            value: 100_000,
            script: script1.clone(),
        };
        let make_tx1 = |with_marker: bool| -> UnhashedTx {
            let mut outputs = vec![TxOutput {
                value: 95_000,
                script: script2.clone(),
            }];
            if with_marker {
                outputs.push(split_marker_tx_output());
            }
            UnhashedTx {
                version: 1,
                inputs: vec![TxInput {
                    prev_out: OutPoint {
                        txid: Sha256d::new([1; 32]),
                        out_idx: 0,
                    },
                    ..Default::default()
                }],
                outputs,
                lock_time: 0,
            }
        };
        let make_block = |height: BlockHeight, hash_byte: u8| -> Block {
            Block {
                hash: Sha256d::new([hash_byte; 32]),
                prev_hash: Sha256d::new([hash_byte - 1; 32]),
                height,
                n_bits: 0x1d00ffff,
                timestamp: 1_796_849_400 + height as i64,
                file_num: 0,
                data_pos: 100,
            }
        };
        let make_block_txs = |height: BlockHeight| -> BlockTxs {
            BlockTxs {
                block_height: height,
                txs: vec![
                    TxEntry {
                        txid: Sha256d::new([10; 32]),
                        data_pos: 180,
                        tx_size: 120,
                        is_coinbase: true,
                        ..Default::default()
                    },
                    TxEntry {
                        txid: Sha256d::new([11; 32]),
                        data_pos: 300,
                        tx_size: 250,
                        is_coinbase: false,
                        ..Default::default()
                    },
                ],
            }
        };

        let blocks = [
            // Height 1: no marker tx
            (
                make_block(1, 9),
                vec![make_coinbase(), make_tx1(false)],
                false,
            ),
            // Height 2: identical except tx1 carries the marker output
            (
                make_block(2, 10),
                vec![make_coinbase(), make_tx1(true)],
                true,
            ),
        ];
        for (block, txs, with_marker) in blocks {
            let block_txs = make_block_txs(block.height);
            let mut batch = WriteBatch::default();
            writer.insert_block_txs(&mut batch, &block, &txs, &block_txs, |_tx_pos, _input_idx| {
                &spent_output
            })?;
            db.write_batch(batch)?;

            let height = block.height;
            let stats = reader.by_height(height)?.expect("block stats missing");
            assert_eq!(stats.num_txs, 2);
            assert_eq!(stats.num_inputs, 2);
            assert_eq!(stats.sum_input_sats, 100_000);
            assert_eq!(stats.sum_coinbase_output_sats, 260_000_000);
            assert_eq!(stats.sum_normal_output_sats, 95_000);
            assert_eq!(stats.sum_burned_sats, 0);
            if with_marker {
                assert_eq!(stats.num_outputs, 4);
            } else {
                assert_eq!(stats.num_outputs, 3);
            }
            // The marker's -2 sats must not distort the implied fee:
            // sum_input_sats - sum_normal_output_sats == true fee (5_000 sats)
            assert_eq!(
                stats.sum_input_sats - stats.sum_normal_output_sats,
                5_000
            );
        }

        // Delta between the paired blocks: exactly one extra output, every
        // satoshi sum identical
        let plain = reader.by_height(1)?.unwrap();
        let marker = reader.by_height(2)?.unwrap();
        assert_eq!(marker.num_outputs - plain.num_outputs, 1);
        assert_eq!(marker.sum_input_sats, plain.sum_input_sats);
        assert_eq!(
            marker.sum_normal_output_sats,
            plain.sum_normal_output_sats
        );
        assert_eq!(marker.sum_coinbase_output_sats, plain.sum_coinbase_output_sats);
        assert_eq!(marker.sum_burned_sats, plain.sum_burned_sats);

        Ok(())
    }
}
