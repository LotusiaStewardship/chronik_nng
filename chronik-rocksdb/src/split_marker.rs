use bitcoinsuite_core::{Script, TxOutput, UnhashedTx};

/// Value of the ADR 004 split marker output (`-2` satoshis).
pub const SPLIT_MARKER_VALUE: i64 = -2;

/// 20-byte HASH160 payload of the ADR 004 split marker P2PKH scriptPubKey.
pub const SPLIT_MARKER_PKH: [u8; 20] = [
    0x3c, 0xef, 0x0a, 0xa1, 0xe7, 0x8a, 0x89, 0x1f, 0x8a, 0xa3, 0x4e, 0x08, 0x83, 0x16, 0x05, 0xe0,
    0x85, 0xfb, 0xc6, 0x74,
];

/// Exact 25-byte P2PKH scriptPubKey of the ADR 004 split marker:
/// `OP_DUP OP_HASH160 <SPLIT_MARKER_PKH> OP_EQUALVERIFY OP_CHECKSIG`.
pub const SPLIT_MARKER_SCRIPT: [u8; 25] = [
    0x76, 0xa9, 0x14, 0x3c, 0xef, 0x0a, 0xa1, 0xe7, 0x8a, 0x89, 0x1f, 0x8a, 0xa3, 0x4e, 0x08, 0x83,
    0x16, 0x05, 0xe0, 0x85, 0xfb, 0xc6, 0x74, 0x88, 0xac,
];

/// Returns the canonical ADR 004 split marker `TxOutput`.
pub fn split_marker_tx_output() -> TxOutput {
    TxOutput {
        value: SPLIT_MARKER_VALUE,
        script: Script::from_slice(&SPLIT_MARKER_SCRIPT),
    }
}

/// Returns true if `tx` has the standard coinbase input shape.
pub fn is_coinbase_tx(tx: &UnhashedTx) -> bool {
    tx.inputs.len() == 1 && tx.inputs[0].prev_out.is_coinbase()
}

/// Returns true if `output` matches the ADR 004 split marker value (`-2` sats)
/// and exact 25-byte P2PKH scriptPubKey.
pub fn is_split_marker_tx_output(output: &TxOutput) -> bool {
    output.value == SPLIT_MARKER_VALUE && output.script.bytecode().as_ref() == SPLIT_MARKER_SCRIPT
}

/// Returns true if output `out_idx` of `tx` is the ADR 004 split marker:
/// the last output of a non-coinbase transaction with value `-2` and the exact
/// marker P2PKH scriptPubKey.
pub fn is_split_marker_output(tx: &UnhashedTx, out_idx: usize) -> bool {
    is_split_marker_output_with_coinbase(tx, out_idx, is_coinbase_tx(tx))
}

/// Same as [`is_split_marker_output`], when the caller already knows whether
/// `tx` is a coinbase transaction (e.g. `tx_idx == 0` in a block).
pub fn is_split_marker_output_with_coinbase(
    tx: &UnhashedTx,
    out_idx: usize,
    is_coinbase: bool,
) -> bool {
    if is_coinbase || out_idx.checked_add(1) != Some(tx.outputs.len()) {
        return false;
    }
    tx.outputs
        .get(out_idx)
        .map(is_split_marker_tx_output)
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use bitcoinsuite_core::{OutPoint, Script, Sha256d, ShaRmd160, TxInput, TxOutput, UnhashedTx};
    use pretty_assertions::assert_eq;

    use crate::{
        is_split_marker_output, is_split_marker_output_with_coinbase, is_split_marker_tx_output,
        split_marker_tx_output, SPLIT_MARKER_PKH, SPLIT_MARKER_SCRIPT, SPLIT_MARKER_VALUE,
    };

    #[test]
    fn test_split_marker_constants() {
        assert_eq!(SPLIT_MARKER_VALUE, -2);
        assert_eq!(
            hex::encode(SPLIT_MARKER_PKH),
            "3cef0aa1e78a891f8aa34e08831605e085fbc674"
        );
        assert_eq!(
            hex::encode(SPLIT_MARKER_SCRIPT),
            "76a9143cef0aa1e78a891f8aa34e08831605e085fbc67488ac"
        );
        let p2pkh = Script::p2pkh(&ShaRmd160::new(SPLIT_MARKER_PKH));
        assert_eq!(p2pkh.bytecode().as_ref(), SPLIT_MARKER_SCRIPT);
    }

    #[test]
    fn test_split_marker_detection() {
        let normal_output = TxOutput {
            value: 1000,
            script: Script::p2pkh(&ShaRmd160::new([1; 20])),
        };
        let marker_output = split_marker_tx_output();
        assert!(is_split_marker_tx_output(&marker_output));
        assert!(!is_split_marker_tx_output(&normal_output));

        // Non-coinbase tx with marker as last output
        let non_coinbase_input = TxInput {
            prev_out: OutPoint {
                txid: Sha256d::new([7; 32]),
                out_idx: 0,
            },
            ..Default::default()
        };
        let tx = UnhashedTx {
            version: 1,
            inputs: vec![non_coinbase_input.clone()],
            outputs: vec![normal_output.clone(), marker_output.clone()],
            lock_time: 0,
        };
        assert!(!is_split_marker_output(&tx, 0));
        assert!(is_split_marker_output(&tx, 1));
        assert!(!is_split_marker_output(&tx, 2));
        assert!(!is_split_marker_output(&tx, usize::MAX));

        // Marker script in non-last position does not match
        let tx_non_last = UnhashedTx {
            version: 1,
            inputs: vec![non_coinbase_input.clone()],
            outputs: vec![marker_output.clone(), normal_output.clone()],
            lock_time: 0,
        };
        assert!(!is_split_marker_output(&tx_non_last, 0));
        assert!(!is_split_marker_output(&tx_non_last, 1));

        // Marker script with wrong value does not match
        for wrong_value in [-3, -1, 0, 2, 1000] {
            let tx_wrong_val = UnhashedTx {
                version: 1,
                inputs: vec![non_coinbase_input.clone()],
                outputs: vec![TxOutput {
                    value: wrong_value,
                    script: Script::from_slice(&SPLIT_MARKER_SCRIPT),
                }],
                lock_time: 0,
            };
            assert!(!is_split_marker_output(&tx_wrong_val, 0));
        }

        // Different script with value -2 does not match
        let tx_wrong_script = UnhashedTx {
            version: 1,
            inputs: vec![non_coinbase_input],
            outputs: vec![TxOutput {
                value: SPLIT_MARKER_VALUE,
                script: Script::p2pkh(&ShaRmd160::new([2; 20])),
            }],
            lock_time: 0,
        };
        assert!(!is_split_marker_output(&tx_wrong_script, 0));

        // Coinbase tx is exempt even if last output matches marker shape
        let coinbase_tx = UnhashedTx {
            version: 1,
            inputs: vec![TxInput {
                prev_out: OutPoint {
                    txid: Sha256d::new([0; 32]),
                    out_idx: 0xffff_ffff,
                },
                ..Default::default()
            }],
            outputs: vec![normal_output, marker_output],
            lock_time: 0,
        };
        assert!(!is_split_marker_output(&coinbase_tx, 1));
        assert!(!is_split_marker_output_with_coinbase(&tx, 1, true));
    }

    #[test]
    fn test_split_marker_near_miss_not_exempt() {
        // Outputs that superficially resemble the ADR 004 split marker but
        // must NOT match `is_split_marker_tx_output` / `is_split_marker_output*`,
        // guarding against over-exemption.
        let non_coinbase_input = TxInput {
            prev_out: OutPoint {
                txid: Sha256d::new([7; 32]),
                out_idx: 0,
            },
            ..Default::default()
        };
        let make_last_output_tx = |script: Script| -> UnhashedTx {
            UnhashedTx {
                version: 1,
                inputs: vec![non_coinbase_input.clone()],
                outputs: vec![TxOutput {
                    value: SPLIT_MARKER_VALUE,
                    script,
                }],
                lock_time: 0,
            }
        };

        // Truncated / partial P2PKH byte strings matching a prefix of the
        // marker script with value -2 do not match, at any truncation length
        let truncated_script = |len: usize| -> Script {
            Script::from_slice(&SPLIT_MARKER_SCRIPT[..len])
        };
        for len in 1..SPLIT_MARKER_SCRIPT.len() {
            let tx_truncated = make_last_output_tx(truncated_script(len));
            assert!(
                !is_split_marker_tx_output(&tx_truncated.outputs[0]),
                "truncated marker script prefix of {len} bytes must not match"
            );
            assert!(
                !is_split_marker_output(&tx_truncated, 0),
                "truncated marker script prefix of {len} bytes must not exempt output 0"
            );
        }

        // Marker script embedded inside an OP_RETURN payload with value -2
        // does not match
        let tx_opreturn = make_last_output_tx(Script::opreturn(&[&SPLIT_MARKER_SCRIPT[..]]));
        assert!(!is_split_marker_tx_output(&tx_opreturn.outputs[0]));
        assert!(!is_split_marker_output(&tx_opreturn, 0));

        // Marker script plus one extra trailing byte with value -2 does not
        // match
        let mut extended_script = SPLIT_MARKER_SCRIPT.to_vec();
        extended_script.push(0x51);
        let tx_extended = make_last_output_tx(Script::from_slice(&extended_script));
        assert!(!is_split_marker_tx_output(&tx_extended.outputs[0]));
        assert!(!is_split_marker_output(&tx_extended, 0));

        // Same near-misses stay non-exempt when the caller already knows the
        // tx is not coinbase, and stay exempt-neutral for coinbase callers
        let tx_truncated_last = make_last_output_tx(truncated_script(SPLIT_MARKER_SCRIPT.len() - 1));
        assert!(!is_split_marker_output_with_coinbase(&tx_truncated_last, 0, false));
        assert!(!is_split_marker_output_with_coinbase(&tx_opreturn, 0, false));
        assert!(!is_split_marker_output_with_coinbase(&tx_extended, 0, false));
        assert!(!is_split_marker_output_with_coinbase(&tx_opreturn, 0, true));
        assert!(!is_split_marker_output_with_coinbase(&tx_extended, 0, true));
    }
}
