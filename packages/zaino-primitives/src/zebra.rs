//! Conversion: `zebra_chain` types → domain types (feature `zebra`).
//!
//! Each function maps one zebra type to one domain type, as a named function
//! and never a `From`: the zebra → domain step is the validation of a foreign
//! value. The `block_from_zebra` entry point composes them.

use crate::types::{
    Block, BlockCommitments, BlockHash, BlockHeader, CoinbaseBundle, CompactCiphertext,
    CompactCiphertextLength, CompactDifficulty, CompactDifficultyError, EphemeralKey,
    EquihashSolution, Height, MerkleRoot, MinerSignal, NoteCommitment, Nullifier, OrchardAction,
    OrchardData, PqLock, PqOutput, SaplingData, SaplingOutput, SaplingSpend, Script,
    SignedZatoshis, SproutData, Transaction, TransactionId, TransparentData, TransparentInput,
    TransparentOutput, V7Data, ValuePoolDeltas, Zatoshis,
};

/// An Orchard-shaped action as zebra's transaction accessors yield it.
type AuthorizedAction =
    orchard::Action<<orchard::bundle::Authorized as orchard::bundle::Authorization>::SpendAuth>;

/// Errors during conversion from zebra types.
#[derive(Debug, thiserror::Error)]
pub enum ConvertError {
    /// Block height couldn't be extracted or validated.
    #[error("height: {0}")]
    Height(String),
    /// A value exceeded protocol limits.
    #[error("value overflow: {0}")]
    Value(String),
    /// The converted transactions did not form a valid block.
    #[error("block: {0}")]
    Block(String),
    /// The header's difficulty threshold failed the domain's validation.
    ///
    /// A zebra header holds an already-validated difficulty, so this only
    /// fires if the two implementations disagree about the acceptance set —
    /// exactly what this crate's differential tests pin down.
    #[error("difficulty: {0}")]
    Difficulty(#[from] CompactDifficultyError),
    /// A note ciphertext too short to contain the compact scanning prefix.
    ///
    /// Zebra hands over full 580-byte ciphertexts, so this only fires on
    /// corrupt data. A short ciphertext is failed loud rather than padded or
    /// sliced into a panic: no wallet could scan the block regardless, and
    /// inventing bytes would hide the corruption.
    #[error("ciphertext too short for the compact prefix: {0}")]
    Ciphertext(#[from] CompactCiphertextLength),
    /// A transaction version this conversion does not read.
    #[error("transaction version {0} is not converted")]
    UnconvertedVersion(u32),
}

/// Take the 52-byte compact scanning prefix off a full note ciphertext.
///
/// Rejects a source shorter than the prefix with the length actually seen;
/// bytes past the prefix are the rest of the full ciphertext and are dropped.
fn compact_prefix(enc: &[u8]) -> Result<CompactCiphertext, ConvertError> {
    let head = enc.get(..CompactCiphertext::LENGTH).unwrap_or(enc);
    Ok(CompactCiphertext::try_new(head)?)
}

/// Convert a zebra block into a domain [`Block`].
pub fn block_from_zebra(zb: &zebra_chain::block::Block) -> Result<Block, ConvertError> {
    let header = header_from_zebra(zb)?;
    let transactions = zb
        .transactions
        .iter()
        .map(|tx| transaction_from_zebra(tx))
        .collect::<Result<Vec<_>, _>>()?;
    let size = zebra_chain::serialization::ZcashSerialize::zcash_serialized_size(zb);
    let size =
        u32::try_from(size).map_err(|_| ConvertError::Value(format!("{size}-byte block")))?;
    Block::try_new(header, transactions, size).map_err(|e| ConvertError::Block(e.to_string()))
}

/// Convert just the header — skips all transaction parsing.
/// Much faster for header-only indexes on large blocks.
pub fn header_from_zebra(zb: &zebra_chain::block::Block) -> Result<BlockHeader, ConvertError> {
    let h = &zb.header;
    let height = zb
        .coinbase_height()
        .ok_or_else(|| ConvertError::Height("no coinbase height".into()))?;

    Ok(BlockHeader {
        hash: BlockHash::from(zb.hash().0),
        version: h.version,
        prev_hash: BlockHash::from(h.previous_block_hash.0),
        height: Height::try_from(height.0).map_err(|e| ConvertError::Height(e.to_string()))?,
        time: h.time.timestamp() as u32,
        merkle_root: MerkleRoot::from(h.merkle_root.0),
        block_commitments: BlockCommitments::from(*h.commitment_bytes),
        // Zebra exposes no raw-bits accessor, so the value crosses as its
        // display-order bytes, through the primitives door of the same shape.
        bits: CompactDifficulty::try_from_be_bytes(
            h.difficulty_threshold.bytes_in_display_order(),
        )?,
        nonce: *h.nonce,
        solution: solution_from_zebra(h.solution),
    })
}

/// Convert a zebra Equihash solution into the domain's.
fn solution_from_zebra(solution: zebra_chain::work::equihash::Solution) -> EquihashSolution {
    match solution {
        zebra_chain::work::equihash::Solution::Common(bytes) => EquihashSolution::Standard(bytes),
        zebra_chain::work::equihash::Solution::Regtest(bytes) => EquihashSolution::Regtest(bytes),
    }
}

/// Convert one zebra transaction into the domain's.
///
/// A transaction carries no position: its slot in a block, and so whether it is
/// the coinbase, is the block's to know (see [`block_from_zebra`], which reads
/// it from order). A mempool transaction is in no block and has no position to
/// invent.
///
/// Public because the mempool stream converts a single transaction rather than
/// a whole block; every other caller reaches this through
/// [`block_from_zebra`].
pub fn transaction_from_zebra(
    tx: &zebra_chain::transaction::Transaction,
) -> Result<Transaction, ConvertError> {
    let v7 = match tx.version() {
        ..=6 => None,
        7 => Some(v7_from_zebra(tx)?),
        version => return Err(ConvertError::UnconvertedVersion(version)),
    };
    Ok(Transaction {
        txid: TransactionId::from(tx.hash().0),
        transparent: transparent_from_zebra(tx)?,
        sprout: sprout_from_zebra(tx)?,
        sapling: sapling_from_zebra(tx)?,
        orchard: orchard_from_zebra(tx)?,
        ironwood: ironwood_from_zebra(tx)?,
        v7,
    })
}

/// ZIP 248's bundle types that are value pool deltas only, or no pool's.
mod bundle_type {
    pub(super) const TRANSPARENT: u64 = 0;
    pub(super) const COINBASE: u64 = 1;
    pub(super) const FEE: u64 = 5;
    pub(super) const NSM: u64 = 6;
}

fn zatoshis(value: impl Into<u64>) -> Result<Zatoshis, ConvertError> {
    Zatoshis::new(value.into()).map_err(|e| ConvertError::Value(e.to_string()))
}

/// What a v7 transaction carries beside its bundles.
fn v7_from_zebra(tx: &zebra_chain::transaction::Transaction) -> Result<V7Data, ConvertError> {
    // an absent entry is zero (ZIP 248)
    let delta = |bundle_type: u64| {
        let value = tx
            .value_pool_deltas()
            .iter()
            .find(|(entry, _)| entry.to_u64() == bundle_type)
            .map_or(0, |(_, (_, value))| i64::from(*value));
        SignedZatoshis::try_new(value).map_err(|e| ConvertError::Value(e.to_string()))
    };
    let coinbase = tx
        .coinbase_bundle()
        .map(|bundle| {
            let signals = bundle.miner_signals();
            Ok::<_, ConvertError>(CoinbaseBundle {
                block_height: Height::try_from(u32::from(bundle.block_height()))
                    .map_err(|e| ConvertError::Height(e.to_string()))?,
                block_subsidy: zatoshis(bundle.block_subsidy())?,
                lockbox_deposits: bundle
                    .lockbox_deposits()
                    .iter()
                    .map(|(id, value)| {
                        let id = u32::try_from(id.to_u64())
                            .map_err(|_| ConvertError::Value(format!("lockbox {}", id.to_u64())))?;
                        Ok((id, zatoshis(*value)?))
                    })
                    .collect::<Result<_, ConvertError>>()?,
                coinbase_data: bundle.coinbase_data().to_vec(),
                miner_signals: signals
                    .into_iter()
                    .flat_map(|signals| signals.signals())
                    .map(|signal| MinerSignal {
                        signal_code: signal.signal_code().to_u8(),
                        level_of_support: signal.level_of_support().to_u8(),
                    })
                    .collect(),
                poll_digest: signals.map(|signals| signals.poll_digest().to_bytes()),
            })
        })
        .transpose()?;
    Ok(V7Data {
        deltas: ValuePoolDeltas {
            transparent: delta(bundle_type::TRANSPARENT)?,
            coinbase: delta(bundle_type::COINBASE)?,
            fee: delta(bundle_type::FEE)?,
            nsm: delta(bundle_type::NSM)?,
        },
        coinbase,
    })
}

fn sprout_from_zebra(
    tx: &zebra_chain::transaction::Transaction,
) -> Result<SproutData, ConvertError> {
    let joinsplits = tx.sprout_joinsplit_descriptions().count();
    let value_balance = tx
        .sprout_value_balance()
        .map_err(|e| ConvertError::Value(e.to_string()))?
        .sprout_amount();
    Ok(SproutData {
        joinsplits: u32::try_from(joinsplits).unwrap_or(u32::MAX),
        value_balance: SignedZatoshis::try_new(i64::from(value_balance))
            .map_err(|e| ConvertError::Value(e.to_string()))?,
    })
}

fn transparent_from_zebra(
    tx: &zebra_chain::transaction::Transaction,
) -> Result<TransparentData, ConvertError> {
    let inputs = tx
        .inputs()
        .iter()
        .filter_map(|input| match input {
            zebra_chain::transparent::Input::PrevOut { outpoint, .. } => Some(TransparentInput {
                prev_txid: TransactionId::from(outpoint.hash.0),
                prev_index: outpoint.index,
            }),
            zebra_chain::transparent::Input::Coinbase { .. } => None,
        })
        .collect();

    let outputs = tx
        .outputs()
        .iter()
        .map(|out| {
            Ok(TransparentOutput {
                value: Zatoshis::new(u64::from(out.value))
                    .map_err(|e| ConvertError::Height(e.to_string()))?,
                script: Script::new(out.lock_script.as_raw_bytes().to_vec()),
            })
        })
        .collect::<Result<Vec<_>, ConvertError>>()?;

    let pq_inputs = tx
        .pq_spent_outpoints()
        .map(|outpoint| TransparentInput {
            prev_txid: TransactionId::from(outpoint.hash.0),
            prev_index: outpoint.index,
        })
        .collect();
    let pq_outputs = tx
        .pq_outputs()
        .iter()
        .map(|output| {
            Ok(PqOutput {
                value: zatoshis(output.value)?,
                lock: PqLock {
                    format: output.lock.format.to_u8(),
                    scheme: output.lock.scheme.to_u8(),
                    commitment: output.lock.commitment,
                },
            })
        })
        .collect::<Result<Vec<_>, ConvertError>>()?;

    Ok(TransparentData {
        inputs,
        outputs,
        pq_inputs,
        pq_outputs,
    })
}

fn sapling_from_zebra(
    tx: &zebra_chain::transaction::Transaction,
) -> Result<SaplingData, ConvertError> {
    Ok(SaplingData {
        spends: tx
            .sapling_nullifiers()
            .map(|nf| SaplingSpend {
                nullifier: Nullifier::from(<[u8; 32]>::from(nf)),
            })
            .collect(),
        outputs: tx
            .sapling_outputs()
            .map(|out| {
                Ok(SaplingOutput {
                    cmu: NoteCommitment::from(out.cmu().to_bytes()),
                    ephemeral_key: EphemeralKey::from(out.ephemeral_key().0),
                    enc_ciphertext: compact_prefix(out.enc_ciphertext())?,
                })
            })
            .collect::<Result<Vec<_>, ConvertError>>()?,
        value_balance: SignedZatoshis::try_new(i64::from(
            tx.sapling_value_balance().sapling_amount(),
        ))
        .map_err(|e| ConvertError::Value(e.to_string()))?,
    })
}

fn orchard_from_zebra(
    tx: &zebra_chain::transaction::Transaction,
) -> Result<OrchardData, ConvertError> {
    orchard_shaped_from_zebra(
        tx.orchard_actions(),
        i64::from(tx.orchard_value_balance().orchard_amount()),
    )
}

fn ironwood_from_zebra(
    tx: &zebra_chain::transaction::Transaction,
) -> Result<OrchardData, ConvertError> {
    orchard_shaped_from_zebra(
        tx.ironwood_actions(),
        i64::from(tx.ironwood_value_balance().ironwood_amount()),
    )
}

/// Convert an Orchard-shaped action stream and its value balance.
///
/// Shared by the Orchard and Ironwood pools: Ironwood actions are the same
/// `orchard::Action` type, so the two differ only in which accessors the
/// caller reads them from. Keeping one conversion means a fix to action
/// handling cannot reach one pool and miss the other.
fn orchard_shaped_from_zebra<'a>(
    actions: impl Iterator<Item = &'a AuthorizedAction>,
    value_balance: i64,
) -> Result<OrchardData, ConvertError> {
    Ok(OrchardData {
        actions: actions
            .map(|act| {
                let note = act.encrypted_note();
                Ok(OrchardAction {
                    nullifier: Nullifier::from(act.nullifier().to_bytes()),
                    cmx: NoteCommitment::from(act.cmx().to_bytes()),
                    ephemeral_key: EphemeralKey::from(note.epk_bytes),
                    enc_ciphertext: compact_prefix(&note.enc_ciphertext.0)?,
                })
            })
            .collect::<Result<Vec<_>, ConvertError>>()?,
        value_balance: SignedZatoshis::try_new(value_balance)
            .map_err(|e| ConvertError::Value(e.to_string()))?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Orchard and Ironwood share [`orchard_shaped_from_zebra`], so the value
    /// balance must come from the caller rather than being read off a pool
    /// inside it — otherwise one pool's balance would be reported for both.
    #[test]
    fn shared_conversion_reports_the_balance_it_was_given() {
        let empty: [&AuthorizedAction; 0] = [];

        let pool = orchard_shaped_from_zebra(empty.into_iter(), -42).expect("a valid balance");

        assert!(pool.actions.is_empty());
        assert_eq!(
            pool.value_balance,
            SignedZatoshis::try_new(-42).expect("a valid balance")
        );
    }

    /// A source ciphertext shorter than the compact prefix is a typed error.
    ///
    /// Regression test. The prefix take used to be an unchecked `[..52]`
    /// slice, which panics on short input; corrupt source data must instead
    /// surface as a `ConvertError` naming the length seen.
    #[test]
    fn a_short_ciphertext_is_a_typed_error_not_a_panic() {
        let err = compact_prefix(&[0u8; 51]).expect_err("51 bytes cannot fill the prefix");

        assert!(matches!(
            err,
            ConvertError::Ciphertext(CompactCiphertextLength { got: 51 })
        ));
    }

    /// A full-length ciphertext yields its 52-byte head, dropping the rest.
    #[test]
    fn a_full_ciphertext_yields_its_head() {
        let mut full = [0u8; 580];
        full[..52].copy_from_slice(&[0xcd; 52]);

        let prefix = compact_prefix(&full).expect("a full ciphertext always has a head");

        assert_eq!(<[u8; 52]>::from(prefix), [0xcd; 52]);
    }
}

/// Our reading of the consensus constants against zebra's.
///
/// `zaino-consensus` states these itself and depends on no node
/// implementation, because they are protocol facts rather than any
/// implementation's values. That independence is only safe if the two readings
/// are checked against each other somewhere, and this crate — which already
/// owns our relationship to zebra's types — is that somewhere.
///
/// A failure here does not say which side is wrong. It says the protocol moved
/// or one of us misread it, and that the answer needs looking up in the
/// specification rather than copied across.
#[cfg(test)]
mod consensus_agreement {
    #[test]
    fn coinbase_maturity_agrees() {
        assert_eq!(
            zaino_consensus::COINBASE_MATURITY,
            zebra_chain::transparent::MIN_TRANSPARENT_COINBASE_MATURITY
        );
    }

    #[test]
    fn reorg_limit_agrees() {
        assert_eq!(
            zaino_consensus::MAX_BLOCK_REORG_HEIGHT,
            zebra_chain::parameters::constants::MAX_BLOCK_REORG_HEIGHT
        );
    }

    /// The height a testnet starts enforcing the block time drift.
    #[test]
    fn testnet_max_time_start_height_agrees() {
        assert_eq!(
            zaino_consensus::TESTNET_MAX_TIME_START_HEIGHT,
            zebra_chain::parameters::TESTNET_MAX_TIME_START_HEIGHT.0
        );
    }

    /// The proof-of-work limits as zebra states them, per network.
    #[test]
    fn pow_limits_agree() {
        use zebra_chain::parameters::Network;
        use zebra_chain::work::difficulty::ParameterDifficulty as _;
        let compact = |network: Network| network.target_difficulty_limit().to_compact();
        let bits = |compact: zebra_chain::work::difficulty::CompactDifficulty| {
            u32::from_be_bytes(compact.bytes_in_display_order())
        };
        assert_eq!(
            bits(compact(Network::Mainnet)),
            zaino_consensus::POW_LIMIT_BITS
        );
        assert_eq!(
            bits(compact(Network::new_default_testnet())),
            zaino_consensus::TESTNET_POW_LIMIT_BITS
        );
        assert_eq!(
            bits(compact(Network::new_regtest(Default::default()))),
            zaino_consensus::REGTEST_POW_LIMIT_BITS
        );
    }

    /// A header's difficulty as zebrad reports it, across exponents and
    /// mantissas, on every network.
    #[test]
    fn difficulty_agrees() {
        use zebra_chain::parameters::Network;
        for (network, limit) in [
            (Network::Mainnet, zaino_consensus::POW_LIMIT_BITS),
            (
                Network::new_default_testnet(),
                zaino_consensus::TESTNET_POW_LIMIT_BITS,
            ),
            (
                Network::new_regtest(Default::default()),
                zaino_consensus::REGTEST_POW_LIMIT_BITS,
            ),
        ] {
            for exponent in 0x03u32..=0x20 {
                for mantissa in [
                    0x00_0001u32,
                    0x00_7fff,
                    0x07_ffff,
                    0x0f_0f0f,
                    0x12_3456,
                    0x7f_ffff,
                ] {
                    let bits = (exponent << 24) | mantissa;
                    let zebra =
                        zebra_chain::work::difficulty::CompactDifficulty::from_bytes_in_display_order(
                            &bits.to_be_bytes(),
                        )
                        .expect("a valid encoding")
                        .relative_to_network(&network);
                    assert_eq!(
                        zaino_consensus::difficulty(bits, limit).to_bits(),
                        zebra.to_bits(),
                        "{bits:#010x}"
                    );
                }
            }
        }
    }

    #[test]
    fn max_block_bytes_agrees() {
        assert_eq!(
            zaino_consensus::MAX_BLOCK_BYTES,
            zebra_chain::block::MAX_BLOCK_BYTES
        );
    }

    /// Every branch id as zebra states it.
    #[test]
    fn branch_ids_agree() {
        use zaino_consensus::branch_id;
        use zebra_chain::parameters::{ConsensusBranchId, NetworkUpgrade};
        for (upgrade, ours) in [
            (NetworkUpgrade::Overwinter, branch_id::OVERWINTER),
            (NetworkUpgrade::Sapling, branch_id::SAPLING),
            (NetworkUpgrade::Blossom, branch_id::BLOSSOM),
            (NetworkUpgrade::Heartwood, branch_id::HEARTWOOD),
            (NetworkUpgrade::Canopy, branch_id::CANOPY),
            (NetworkUpgrade::Nu5, branch_id::NU5),
            (NetworkUpgrade::Nu6, branch_id::NU6),
            (NetworkUpgrade::Nu6_1, branch_id::NU6_1),
            (NetworkUpgrade::Nu6_2, branch_id::NU6_2),
            (NetworkUpgrade::Nu6_3, branch_id::NU6_3),
            (NetworkUpgrade::Nu7, branch_id::NU7),
            (NetworkUpgrade::Nu8, branch_id::NU8),
        ] {
            assert_eq!(
                upgrade.branch_id(),
                Some(ConsensusBranchId::from(ours)),
                "{upgrade:?}"
            );
        }
    }

    /// NU7's deployment facts (ZIP 259 branch id, Mainnet and Testnet heights,
    /// ZIP 218 block spacing) as zebra states them. A zebra bump that drops or moves
    /// any of these would otherwise surface only on a live chain.
    #[test]
    fn nu7_deployment_agrees() {
        use zebra_chain::parameters::{ConsensusBranchId, Network, NetworkUpgrade};

        assert_eq!(
            NetworkUpgrade::Nu7.branch_id(),
            Some(ConsensusBranchId::from(0x7719_0ad9u32))
        );
        assert_eq!(
            NetworkUpgrade::Nu7.activation_height(&Network::Mainnet),
            Some(zebra_chain::block::Height(3_543_405))
        );
        assert_eq!(
            NetworkUpgrade::Nu7.activation_height(&Network::new_default_testnet()),
            Some(zebra_chain::block::Height(4_465_026))
        );
        assert_eq!(NetworkUpgrade::Nu7.target_spacing().num_seconds(), 25);
    }

    /// zebra compiles ZIP 280's NU8 heights: 4,726,000 on Testnet and
    /// 3,685,000 on Mainnet.
    #[test]
    fn zebra_compiles_zip_280s_nu8_heights() {
        use zebra_chain::parameters::{Network, NetworkUpgrade};

        assert_eq!(
            NetworkUpgrade::Nu8.activation_height(&Network::Mainnet),
            Some(zebra_chain::block::Height(3_685_000))
        );
        assert_eq!(
            NetworkUpgrade::Nu8.activation_height(&Network::new_default_testnet()),
            Some(zebra_chain::block::Height(4_726_000))
        );
    }
}

/// The primitives difficulty pipeline against zebra's, as differential oracle.
///
/// `zaino_primitives::types::CompactDifficulty` implements the whole
/// nBits → target → work conversion natively, against the specification. The
/// safety net for that independence is equality with a consensus
/// implementation on both of the pipeline's judgements:
///
/// - **the acceptance set** — which `u32` values are valid encodings. A
///   disagreement here would let a block through that a validator refuses, or
///   refuse one it accepts;
/// - **the work value** — including *when there is none*: our typed
///   over-width refusal must land exactly where zebra's `to_work` declines.
///
/// A failure does not say which side is wrong, only that the two readings of
/// the specification diverge and the answer needs looking up rather than
/// copied across.
#[cfg(test)]
mod difficulty_agreement {
    use core::num::NonZeroU128;

    use proptest::prelude::*;

    use crate::types::{CompactDifficulty, CompactDifficultyError};

    /// Both pipeline judgements at once: `None` for a rejected encoding,
    /// `Some(None)` for a well-formed target whose work does not fit `u128`,
    /// `Some(Some(work))` otherwise.
    fn primitives_view(bits: u32) -> Option<Option<u128>> {
        match CompactDifficulty::try_from_bits(bits) {
            Ok(cd) => Some(Some(NonZeroU128::from(cd.to_work()).get())),
            Err(CompactDifficultyError::WorkOverWidth { .. }) => Some(None),
            Err(
                CompactDifficultyError::NegativeTarget { .. }
                | CompactDifficultyError::ZeroTarget { .. }
                | CompactDifficultyError::OverflowTarget { .. },
            ) => None,
        }
    }

    /// Zebra's judgements in the same shape. Construction succeeds exactly
    /// when `to_expanded` accepts, and `to_work` is `None` on over-width.
    fn zebra_view(bits: u32) -> Option<Option<u128>> {
        zebra_chain::work::difficulty::CompactDifficulty::from_bytes_in_display_order(
            &bits.to_be_bytes(),
        )
        .ok()
        .map(|compact| compact.to_work().map(|work| work.as_u128()))
    }

    /// Sweeps the encoding space: every exponent, with mantissas chosen to sit
    /// on the boundaries where the two implementations could plausibly
    /// disagree — zero, one, the byte and half-word limits the overflow rules
    /// key off, the sign bit that makes a target negative, and the largest
    /// valid magnitude.
    #[test]
    fn pipeline_agrees_across_the_encoding_space() {
        const MANTISSAS: [u32; 8] = [
            0x00_0000, 0x00_0001, 0x00_00ff, 0x00_0100, 0x00_ffff, 0x01_0000, 0x7f_ffff, 0x80_0000,
        ];

        let mut compared = 0;
        for exponent in 0u32..=0xff {
            for mantissa in MANTISSAS {
                let bits = (exponent << 24) | mantissa;
                assert_eq!(
                    primitives_view(bits),
                    zebra_view(bits),
                    "disagreement at nBits {bits:#010x}"
                );
                compared += 1;
            }
        }

        assert_eq!(compared, 256 * MANTISSAS.len());
    }

    /// The specific edges the sweep's grid could miss, plus the rejection
    /// vectors the store's validated type historically pinned: all-zero, the
    /// sign bit, all-ones, the boundary exponents on both sides of their
    /// mantissa limits, an underflow to zero, and a valid-but-tiny target
    /// whose work exceeds 128 bits.
    #[test]
    fn pipeline_agrees_on_the_edge_vectors() {
        const EDGES: [u32; 14] = [
            0x0000_0000, // zero: no target
            0x0180_0000, // sign bit set: negative target
            u32::MAX,    // all ones
            0x0100_0100, // exponent underflow shifts the mantissa away
            0x0101_0000, // valid target of 1: work over 128 bits
            0x0300_0001, // unscaled target of 1: work over 128 bits
            0x2200_00ff, // boundary exponent, mantissa within a byte
            0x2200_0100, // boundary exponent, mantissa a bit too wide
            0x2100_ffff, // boundary exponent, mantissa within two bytes
            0x2101_0000, // boundary exponent, mantissa a bit too wide
            0x2300_0001, // exponent past every mantissa
            0x1f07_ffff, // mainnet proof-of-work limit (and genesis)
            0x2007_ffff, // testnet/regtest proof-of-work limit
            0x1d00_ffff, // classic minimum-difficulty encoding
        ];

        for bits in EDGES {
            assert_eq!(
                primitives_view(bits),
                zebra_view(bits),
                "disagreement at nBits {bits:#010x}"
            );
        }
    }

    /// Real header bits with their known work, pinned as literals so this
    /// suite still means something if both implementations drifted together.
    #[test]
    fn known_work_vectors() {
        // Zcash mainnet genesis (also the mainnet proof-of-work limit):
        // target 0x07ffff·256^28, work exactly 2^13.
        assert_eq!(primitives_view(0x1f07_ffff), Some(Some(8192)));
        // The testnet/regtest proof-of-work limit: target 0x07ffff·256^29.
        assert_eq!(primitives_view(0x2007_ffff), Some(Some(32)));
        // The Bitcoin-family minimum-difficulty encoding: target 0xffff·256^26.
        assert_eq!(primitives_view(0x1d00_ffff), Some(Some(0x1_0001_0001)));
    }

    proptest! {
        /// Acceptance-set and work equality over arbitrary bit patterns.
        #[test]
        fn pipeline_agrees_on_arbitrary_bits(bits in any::<u32>()) {
            prop_assert_eq!(
                primitives_view(bits),
                zebra_view(bits),
                "disagreement at nBits {:#010x}", bits
            );
        }
    }
}
