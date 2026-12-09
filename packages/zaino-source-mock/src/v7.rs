//! The builder's NU8 blocks: v7 transactions (ZIP 248) through
//! `zaino-encoding`'s encoder, and PQ transparent coins (ZIP 273).
//!
//! From NU8 every transaction without shielded notes is v7: the coinbase by
//! its coinbase bundle, a spend with its stated fee. A transaction adding
//! notes stays v5 or v6, which NU8 still admits, so an NU8 block mixes
//! versions.
//!
//! A v7 coinbase balances: its bundle states the subsidy its outputs and
//! lockbox deposits add up to, and every fee the block's transactions pay is
//! removed from circulation (the NSM contribution), as fees leave the
//! mock's supply at every height. Computing consensus amounts is not the
//! mock's.

use blake2::{digest::consts::U32, Blake2b, Digest as _};
use zaino_encoding::raw::{RawDelta, RawInput, RawOutput, RawPqOutput, RawTransaction};
use zaino_encoding::{bundle_type, CoinbaseAmounts, PQ_FORMAT, PQ_SCHEME};
use zaino_primitives::types::Block;

use crate::block::MockBlock;
use crate::builder::{BlockSpec, FEE, RECIPIENT_SCRIPT};
use crate::encode::{Input, Output, Tx};
use crate::schedule::{Activations, Upgrade};

/// The deferred lockbox's identifier (ZIP 248's registry).
pub const DEFERRED_LOCKBOX: u32 = 0;
/// The FDLDF lockbox's identifier.
pub const FDLDF_LOCKBOX: u32 = 1;

/// The `sighashInfo` of sighash variant 0, the only one defined.
const SIGHASH_INFO: [u8; 1] = [0];
/// A PQ input script's shape: filler of a length no legacy script has.
const PQ_SCRIPT_SIG_LEN: usize = 600;

/// A PQ transparent output.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PqOut {
    pub(crate) value: u64,
    pub(crate) commitment: [u8; 32],
}

/// What a v7 transaction holds beyond the builder's other fields.
#[derive(Default)]
pub(crate) struct V7Fields {
    /// PQ inputs; each script is the PQ input script.
    pub(crate) pq_inputs: Vec<Input>,
    /// PQ outputs, numbered after the legacy outputs.
    pub(crate) pq_outputs: Vec<PqOut>,
    /// The fee a spend pays: inputs less outputs.
    pub(crate) fee: u64,
    /// A coinbase's lockbox deposits: identifier and value, ascending.
    pub(crate) lockbox: Vec<(u32, u64)>,
    /// The fees a coinbase's block collects.
    pub(crate) collected_fees: u64,
}

/// Whether `tx` is built as v7 under `upgrade`: from NU8, without shielded
/// notes. The genesis coinbase has no height a coinbase bundle could state.
pub(crate) fn is_v7(tx: &Tx, upgrade: Upgrade) -> bool {
    let shielded = !(tx.sapling.is_empty() && tx.orchard.is_empty() && tx.ironwood.is_empty());
    let genesis = is_coinbase(tx) && tx.expiry == 0;
    upgrade >= Upgrade::Nu8 && !shielded && !genesis
}

/// The builder's coinbase shape: one input naming the null outpoint.
fn is_coinbase(tx: &Tx) -> bool {
    matches!(tx.inputs.as_slice(), [input] if input.prev_txid == [0; 32] && input.prev_index == u32::MAX)
}

fn raw_input(input: &Input) -> RawInput<'_> {
    RawInput {
        prev_txid: input.prev_txid,
        prev_index: input.prev_index,
        sequence: input.sequence,
        script: Some(&input.script),
        sighash_info: Some(&SIGHASH_INFO),
    }
}

/// `tx` as a v7 transaction under `branch`.
///
/// # Panics
///
/// On a transaction the encoder refuses: the builder made it.
pub(crate) fn transaction(tx: &Tx, branch: u32) -> Vec<u8> {
    let outputs: Vec<RawOutput<'_>> = tx
        .outputs
        .iter()
        .map(|output| RawOutput {
            value: output.value,
            script: &output.script,
        })
        .collect();
    let pq_outputs: Vec<RawPqOutput> = tx
        .v7
        .pq_outputs
        .iter()
        .map(|output| RawPqOutput {
            value: output.value,
            format: PQ_FORMAT,
            scheme: PQ_SCHEME,
            commitment: output.commitment,
        })
        .collect();
    let raw = match tx.inputs.as_slice() {
        // the script the coinbase input carried before v7 is the bundle's
        // data: the height is stated beside it, and the seed tells branches
        // apart
        [input] if is_coinbase(tx) => {
            let paid = outputs
                .iter()
                .map(|output| output.value)
                .chain(pq_outputs.iter().map(|output| output.value))
                .fold(0u64, u64::saturating_add);
            let deposited = tx
                .v7
                .lockbox
                .iter()
                .fold(0u64, |total, (_, value)| total.saturating_add(*value));
            let amounts = CoinbaseAmounts {
                block_subsidy: paid.saturating_add(deposited),
                lockbox_deposits: tx.v7.lockbox.clone(),
                fees: tx.v7.collected_fees,
                nsm_contribution: tx.v7.collected_fees,
            };
            RawTransaction::v7_coinbase(
                branch,
                tx.expiry,
                &amounts,
                &input.script,
                outputs,
                pq_outputs,
            )
            .unwrap_or_else(|error| panic!("the builder's coinbase amounts: {error}"))
        }
        _ => {
            let mut raw = RawTransaction::v7(branch, tx.expiry);
            raw.inputs = tx.inputs.iter().map(raw_input).collect();
            raw.pq_inputs = tx.v7.pq_inputs.iter().map(raw_input).collect();
            raw.outputs = outputs;
            raw.pq_outputs = pq_outputs;
            if !(raw.inputs.is_empty() && raw.pq_inputs.is_empty()) {
                raw.lock_time = Some(0);
            }
            let fee = i64::try_from(tx.v7.fee).unwrap_or(i64::MAX);
            if let Some(v7) = raw.v7.as_mut() {
                // inputs less outputs is the fee, which leaves as the fee delta
                v7.deltas = [
                    (bundle_type::TRANSPARENT, fee),
                    (bundle_type::FEE, fee.saturating_neg()),
                ]
                .into_iter()
                .filter(|(_, value)| *value != 0)
                .map(|(bundle_type, value)| RawDelta { bundle_type, value })
                .collect();
            }
            raw
        }
    };
    raw.encode_v7()
        .unwrap_or_else(|error| panic!("the builder encoded an invalid v7 transaction: {error}"))
}

/// A coinbase's lockbox deposits for `spec`.
///
/// # Panics
///
/// On deposits before NU8: no earlier coinbase states one.
pub(crate) fn lockbox(spec: &BlockSpec, activations: &Activations, height: u32) -> Vec<(u32, u64)> {
    let deposits: Vec<(u32, u64)> = [
        (DEFERRED_LOCKBOX, spec.deferred),
        (FDLDF_LOCKBOX, spec.fdldf),
    ]
    .into_iter()
    .filter(|(_, value)| *value > 0)
    .collect();
    if !deposits.is_empty() && !from_nu8(activations, height) {
        panic!("lockbox deposits at height {height}, before NU8");
    }
    deposits
}

fn from_nu8(activations: &Activations, height: u32) -> bool {
    activations
        .in_force(height)
        .is_some_and(|upgrade| upgrade >= Upgrade::Nu8)
}

/// Gives the block's coinbase the fees its other transactions pay.
pub(crate) fn settle_coinbase(transactions: &mut [Tx]) {
    let Some((coinbase, rest)) = transactions.split_first_mut() else {
        return;
    };
    coinbase.v7.collected_fees = rest
        .iter()
        .fold(0u64, |total, tx| total.saturating_add(tx.v7.fee));
}

/// The block's PQ transactions for `spec`: `pq_funds` each spending one
/// legacy output of `spendable` (after the `spends` the block already took)
/// to a PQ output, then `pq_spends` each spending one PQ coin the parent
/// left to a legacy output. Fewer where fewer are spendable.
///
/// # Panics
///
/// On PQ transactions before NU8.
pub(crate) fn pq_transactions(
    parent: Option<&MockBlock>,
    activations: &Activations,
    height: u32,
    spec: &BlockSpec,
    spendable: &[([u8; 32], u32, u64)],
) -> Vec<Tx> {
    if spec.pq_funds == 0 && spec.pq_spends == 0 {
        return Vec::new();
    }
    if !from_nu8(activations, height) {
        panic!("PQ transactions at height {height}, before NU8");
    }
    // the seed tells a sibling branch's spend apart
    let sequence = u32::MAX.wrapping_sub(spec.seed as u32);
    let funds = spendable
        .iter()
        .filter(|(_, _, value)| *value > FEE)
        .skip(spec.spends as usize)
        .take(spec.pq_funds as usize)
        .map(|(prev_txid, prev_index, value)| Tx {
            inputs: vec![Input {
                prev_txid: *prev_txid,
                prev_index: *prev_index,
                script: crate::builder::P2PKH_SCRIPT_SIG.to_vec(),
                sequence,
            }],
            v7: V7Fields {
                pq_outputs: vec![PqOut {
                    value: value.saturating_sub(FEE),
                    commitment: commitment(prev_txid, *prev_index),
                }],
                fee: FEE,
                ..V7Fields::default()
            },
            ..Tx::empty()
        });
    let coins = parent.map_or(&[][..], |parent| parent.spendable.pq.as_slice());
    let spends = coins
        .iter()
        .filter(|(_, _, value)| *value > FEE)
        .take(spec.pq_spends as usize)
        .map(|(prev_txid, prev_index, value)| Tx {
            outputs: vec![Output {
                value: value.saturating_sub(FEE),
                script: RECIPIENT_SCRIPT.to_vec(),
            }],
            v7: V7Fields {
                pq_inputs: vec![Input {
                    prev_txid: *prev_txid,
                    prev_index: *prev_index,
                    script: vec![0x50; PQ_SCRIPT_SIG_LEN],
                    sequence,
                }],
                fee: FEE,
                ..V7Fields::default()
            },
            ..Tx::empty()
        });
    funds.chain(spends).collect()
}

/// The commitment of the PQ output a spend of `(txid, index)` funds:
/// distinct per funded coin.
fn commitment(txid: &[u8; 32], index: u32) -> [u8; 32] {
    let mut hasher = Blake2b::<U32>::new();
    hasher.update(b"zaino-source-mock PQ commitment");
    hasher.update(txid);
    hasher.update(index.to_le_bytes());
    hasher.finalize().into()
}

/// The PQ coins `block`'s children may spend: its ordinary transactions' PQ
/// outputs no transaction in it spent, as txid, outpoint index and value.
pub(crate) fn pq_spendable(block: &Block) -> Vec<([u8; 32], u32, u64)> {
    let spent: std::collections::HashSet<([u8; 32], u32)> = block
        .transactions()
        .iter()
        .flat_map(|tx| &tx.transparent.pq_inputs)
        .map(|input| (<[u8; 32]>::from(input.prev_txid), input.prev_index))
        .collect();
    block
        .transactions()
        .iter()
        .skip(1)
        .flat_map(|tx| {
            let txid = <[u8; 32]>::from(tx.txid);
            // PQ outputs follow the legacy ones in the outpoint space
            let first = u32::try_from(tx.transparent.outputs.len()).unwrap_or(u32::MAX);
            (first..)
                .zip(&tx.transparent.pq_outputs)
                .map(move |(index, output)| (txid, index, u64::from(output.value)))
        })
        .filter(|(txid, index, _)| !spent.contains(&(*txid, *index)))
        .collect()
}

/// A v7 transaction paying one PQ output of an undefined format and scheme
/// pair, which a decoder must refuse: the encoder will not write one, so
/// this patches the scheme byte of a valid transaction.
pub fn undefined_pq_pair_transaction(branch: u32) -> Vec<u8> {
    const UNDEFINED_SCHEME: u8 = 2;
    let tx = Tx {
        inputs: vec![Input {
            prev_txid: [0x77; 32],
            prev_index: 0,
            script: crate::builder::P2PKH_SCRIPT_SIG.to_vec(),
            sequence: u32::MAX,
        }],
        v7: V7Fields {
            pq_outputs: vec![PqOut {
                value: 5_000,
                commitment: [0xee; 32],
            }],
            fee: FEE,
            ..V7Fields::default()
        },
        ..Tx::empty()
    };
    let mut bytes = transaction(&tx, branch);
    // the PQ output is value, format, scheme, commitment
    let lock = [&[PQ_FORMAT, PQ_SCHEME][..], &[0xee; 32]].concat();
    let at = bytes
        .windows(lock.len())
        .position(|window| window == lock)
        .unwrap_or_else(|| panic!("the transaction holds its PQ output"));
    if let Some(scheme) = bytes.get_mut(at.saturating_add(1)) {
        *scheme = UNDEFINED_SCHEME;
    }
    bytes
}
