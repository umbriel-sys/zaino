//! Types associated with the `getblockdeltas` RPC request.

use crate::serve::jsonrpc::wire::display_hex;

impl BlockDeltas {
    /// Renders the domain type as the served JSON shape.
    pub fn from_domain(deltas: zaino_primitives::types::rpc::BlockDeltas) -> Self {
        Self {
            hash: display_hex(deltas.hash.into()),
            confirmations: deltas.confirmations.to_rpc_i64(),
            size: deltas.size as i64,
            height: deltas.height.into(),
            version: deltas.version,
            merkle_root: display_hex(deltas.merkle_root.into()),
            time: i64::from(deltas.time),
            median_time: i64::from(deltas.median_time),
            // reversed, as zcashd's `blockToDeltasJSON` writes it
            nonce: hex::encode(deltas.nonce.iter().rev().copied().collect::<Vec<u8>>()),
            bits: format!("{:08x}", deltas.bits.as_bits()),
            difficulty: deltas.difficulty,
            chainwork: deltas.chainwork.map(|work| hex::encode(work.to_be_bytes())),
            previous_block_hash: deltas.previous_block_hash.map(|h| display_hex(h.into())),
            next_block_hash: deltas.next_block_hash.map(|h| display_hex(h.into())),
            deltas: deltas
                .deltas
                .into_iter()
                .map(|delta| BlockDelta {
                    txid: display_hex(delta.txid.into()),
                    index: delta.index,
                    inputs: delta
                        .inputs
                        .into_iter()
                        .map(|input| InputDelta {
                            address: String::from(input.address),
                            satoshis: input.satoshis.as_i64(),
                            index: input.index,
                            prevtxid: display_hex(input.prev_txid.into()),
                            prevout: input.prev_output,
                        })
                        .collect(),
                    outputs: delta
                        .outputs
                        .into_iter()
                        .map(|output| OutputDelta {
                            address: String::from(output.address),
                            satoshis: output.satoshis.as_u64(),
                            index: output.index,
                        })
                        .collect(),
                    pq_inputs: delta
                        .pq_inputs
                        .into_iter()
                        .map(|input| InputDelta {
                            address: input.address.as_str().to_owned(),
                            satoshis: input.satoshis.as_i64(),
                            index: input.index,
                            prevtxid: display_hex(input.prev_txid.into()),
                            prevout: input.prev_output,
                        })
                        .collect(),
                    pq_outputs: delta
                        .pq_outputs
                        .into_iter()
                        .map(|output| OutputDelta {
                            address: output.address.as_str().to_owned(),
                            satoshis: output.satoshis.as_u64(),
                            index: output.index,
                        })
                        .collect(),
                })
                .collect(),
        }
    }
}

/// Response to a `getblockdeltas` RPC request.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct BlockDeltas {
    /// The hash of the block.
    pub hash: String,

    /// The number of confirmations.
    pub confirmations: i64,

    /// Serialized block size in bytes.
    pub size: i64,

    /// Block height in the best chain.
    pub height: u32,

    /// Block header version.
    pub version: u32,

    /// The merkle root of the block.
    #[serde(rename = "merkleroot")]
    pub merkle_root: String,

    /// Per-transaction transparent deltas for this block.
    /// Each entry corresponds to a transaction at position `index` in the block and
    /// contains:
    /// - `inputs`: non-coinbase vins with **negative** zatoshi amounts and their prevouts,
    /// - `outputs`: vouts with exactly one transparent address and **positive** amounts.
    pub deltas: Vec<BlockDelta>,

    /// Block header timestamp as set by the miner.
    pub time: i64,

    /// Median-Time-Past (MTP) of this block, i.e. the median of the timestamps of
    /// this block and up to the 10 previous blocks `[N-10 … N]` (Unix epoch seconds).
    #[serde(rename = "mediantime")]
    pub median_time: i64,

    /// Block header nonce encoded as hex (Equihash nonce).
    pub nonce: String,

    /// Compact target (“nBits”) as a hex string, e.g. `"1d00ffff"`.
    pub bits: String,

    /// Difficulty corresponding to `bits` (relative to minimum difficulty, e.g. `1.0`).
    pub difficulty: f64,

    /// Cumulative chain work at this block (hex); omitted where not known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chainwork: Option<String>,

    /// Previous block hash as hex, or `None` for genesis.
    #[serde(skip_serializing_if = "Option::is_none", rename = "previousblockhash")]
    pub previous_block_hash: Option<String>,

    /// Next block hash in the active chain, if known. Omitted for the current tip
    /// or for blocks not in the active chain.
    #[serde(skip_serializing_if = "Option::is_none", rename = "nextblockhash")]
    pub next_block_hash: Option<String>,
}

/// Per-transaction transparent deltas within a block, as returned by
/// `getblockdeltas`. One `BlockDelta` is emitted for each transaction in
/// the block, at the transaction’s position (`index`).
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, PartialEq)]
pub struct BlockDelta {
    /// Transaction hash.
    pub txid: String,

    /// Zero-based position of this transaction within the block.
    pub index: u32,

    /// Transparent input deltas (non-coinbase only).
    ///
    /// Each entry spends a previous transparent output and records a **negative**
    /// amount in zatoshis. Inputs that do not resolve to exactly one transparent
    /// address are omitted.
    pub inputs: Vec<InputDelta>,

    /// Transparent output deltas.
    ///
    /// Each entry pays exactly one transparent address and records a **positive**
    /// amount in zatoshis. Outputs without a single transparent address (e.g.,
    /// OP_RETURN, bare multisig with multiple addresses) are omitted.
    pub outputs: Vec<OutputDelta>,

    /// PQ input deltas (ZIP 273), omitted when there are none: `address` is
    /// the canonical lookup string, `index` the position in `pqvin`, and
    /// `prevout` an index in the spent transaction's outpoint space.
    #[serde(rename = "pqinputs", default, skip_serializing_if = "Vec::is_empty")]
    pub pq_inputs: Vec<InputDelta>,

    /// PQ output deltas, omitted when there are none: `index` is the
    /// output's index in the outpoint space, after the legacy outputs.
    #[serde(rename = "pqoutputs", default, skip_serializing_if = "Vec::is_empty")]
    pub pq_outputs: Vec<OutputDelta>,
}

/// A single transparent input delta within a transaction.
///
/// Represents spending of a specific previous output (`prevtxid`/`prevout`)
/// to a known transparent address. Amounts are **negative** (funds leaving).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct InputDelta {
    /// Transparent address that the spent prevout paid to.
    pub address: String,

    /// Amount in zatoshis, **negative** for inputs/spends.
    pub satoshis: i64,

    /// Zero-based vin index within the transaction.
    pub index: u32,

    /// Hash of the previous transaction containing the spent output.
    pub prevtxid: String,

    /// Output index (`vout`) in `prevtxid` that is being spent.
    pub prevout: u32,
}

/// A single transparent output delta within a transaction.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct OutputDelta {
    /// Transparent address paid by this output.
    pub address: String,

    /// Amount in zatoshis, **non-negative**.
    pub satoshis: u64,

    /// Zero-based vout index within the transaction.
    pub index: u32,
}

#[cfg(test)]
mod tests {
    use super::*;
    use zaino_primitives::types::{
        self as domain, Height, SignedZatoshis, TransparentAddress, Zatoshis,
    };

    /// Asymmetric under reversal, so a missing or doubled byte-reversal shows up.
    const ASYMMETRIC: [u8; 32] = [
        0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee,
        0xff, 0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd,
        0xee, 0x01,
    ];

    fn sample() -> domain::rpc::BlockDeltas {
        domain::rpc::BlockDeltas {
            hash: domain::BlockHash::from(ASYMMETRIC),
            confirmations: domain::BlockConfirmations::Confirmed(
                std::num::NonZeroU32::new(7).expect("non-zero"),
            ),
            size: 1_234,
            height: Height::try_from(42u32).unwrap(),
            version: 4,
            merkle_root: domain::MerkleRoot::from([0xaa; 32]),
            deltas: vec![domain::rpc::BlockDelta {
                txid: domain::TransactionId::from(ASYMMETRIC),
                index: 1,
                inputs: vec![domain::rpc::InputDelta {
                    address: TransparentAddress::try_new("t1Hsc1LR8yKnbbe3twRp88p6vFfC5t7DLbs")
                        .expect("valid mainnet t1"),
                    satoshis: SignedZatoshis::try_new(-5_000).expect("within the supply"),
                    index: 0,
                    prev_txid: domain::TransactionId::from([0xbb; 32]),
                    prev_output: 3,
                }],
                outputs: vec![domain::rpc::OutputDelta {
                    address: TransparentAddress::try_new("t3JZcvsuaXE6ygokL4XUiZSTrQBUoPYFnXJ")
                        .expect("valid mainnet t3"),
                    satoshis: Zatoshis::new(5_000).unwrap(),
                    index: 0,
                }],
                pq_inputs: Vec::new(),
                pq_outputs: Vec::new(),
            }],
            time: 1_700_000_000,
            median_time: 1_699_999_000,
            nonce: ASYMMETRIC,
            bits: domain::CompactDifficulty::try_from_bits(0x1d00_ffff).expect("valid nBits"),
            difficulty: 1.0,
            chainwork: Some(domain::AbsoluteChainWork::new(
                core::num::NonZeroU128::new(0x0102).expect("nonzero literal"),
            )),
            previous_block_hash: Some(domain::BlockHash::from([0xdd; 32])),
            next_block_hash: None,
        }
    }

    /// Pins the legacy full node's field names and encodings. A rename here is a wire break.
    #[test]
    fn renders_legacy_field_names_and_encodings() {
        let wire = BlockDeltas::from_domain(sample());
        let json = serde_json::to_value(&wire).unwrap();

        let mut display_order = ASYMMETRIC;
        display_order.reverse();
        assert_eq!(json["hash"], hex::encode(display_order));
        assert_eq!(json["deltas"][0]["txid"], hex::encode(display_order));

        // zcashd writes the nonce reversed, and the chain work as 64 digits
        assert_eq!(json["nonce"], hex::encode(display_order));
        assert_eq!(json["chainwork"], format!("{:064x}", 0x0102));
        let unknown = domain::rpc::BlockDeltas {
            chainwork: None,
            ..sample()
        };
        let unknown = serde_json::to_value(BlockDeltas::from_domain(unknown)).unwrap();
        assert!(
            unknown.get("chainwork").is_none(),
            "unknown work is omitted"
        );
        assert_eq!(json["bits"], "1d00ffff");
        assert_eq!(json["mediantime"], 1_699_999_000i64);
        assert_eq!(json["merkleroot"], hex::encode([0xaa; 32]));
        assert_eq!(json["previousblockhash"], hex::encode([0xdd; 32]));
        assert!(
            json.get("nextblockhash").is_none(),
            "an absent next block is omitted, not null"
        );

        // A spend is negative and a payment positive, in zatoshis either way.
        assert_eq!(json["deltas"][0]["inputs"][0]["satoshis"], -5_000i64);
        assert_eq!(json["deltas"][0]["inputs"][0]["prevout"], 3);
        assert_eq!(json["deltas"][0]["outputs"][0]["satoshis"], 5_000i64);
        // no PQ activity: neither PQ list is written
        let delta = json["deltas"][0].as_object().expect("an object");
        assert!(!delta.contains_key("pqinputs") && !delta.contains_key("pqoutputs"));
    }

    /// PQ inputs and outputs have lists of their own under the canonical
    /// lookup address (D12): an input by its place in `pqvin`, an output by
    /// its index in the outpoint space.
    #[test]
    fn pq_deltas_have_their_own_lists() {
        use zaino_primitives::types::{Network, PqKey, PqLookupAddress};
        let key = PqKey {
            scheme: 1,
            commitment: [0x5a; 32],
        };
        let address = PqLookupAddress::from_key(key, Network::Regtest).expect("encodes");
        let mut deltas = sample();
        deltas.deltas[0].pq_inputs = vec![domain::rpc::PqInputDelta {
            address: address.clone(),
            satoshis: SignedZatoshis::try_new(-7_000).expect("within the supply"),
            index: 0,
            prev_txid: domain::TransactionId::from([0xbb; 32]),
            prev_output: 4,
        }];
        deltas.deltas[0].pq_outputs = vec![domain::rpc::PqOutputDelta {
            address: address.clone(),
            satoshis: Zatoshis::new(6_000).unwrap(),
            index: 1,
        }];
        let json = serde_json::to_value(BlockDeltas::from_domain(deltas)).unwrap();
        assert_eq!(
            json["deltas"][0]["pqinputs"],
            serde_json::json!([{
                "address": address.as_str(),
                "satoshis": -7_000,
                "index": 0,
                "prevtxid": hex::encode([0xbb; 32]),
                "prevout": 4,
            }])
        );
        assert_eq!(
            json["deltas"][0]["pqoutputs"],
            serde_json::json!([{ "address": address.as_str(), "satoshis": 6_000, "index": 1 }])
        );
    }

    /// The largest-magnitude delta a [`SignedZatoshis`] can hold renders on the
    /// wire. The wire's money range and the delta's supply bound coincide, so a
    /// value beyond the wire's range cannot reach this conversion:
    /// [`SignedZatoshis::try_new`] refuses it upstream when the delta is built.
    #[test]
    fn an_input_at_the_supply_extreme_renders() {
        let max = i64::from(SignedZatoshis::MAX);

        let mut deltas = sample();
        deltas.deltas[0].inputs[0].satoshis =
            SignedZatoshis::try_new(-max).expect("the supply extreme is a valid delta");

        let wire = BlockDeltas::from_domain(deltas);
        let json = serde_json::to_value(&wire).unwrap();

        assert_eq!(json["deltas"][0]["inputs"][0]["satoshis"], -max);
    }
}
