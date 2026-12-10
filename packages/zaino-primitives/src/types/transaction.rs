//! Transaction and per-pool data.

use std::collections::BTreeMap;

use super::{
    CompactCiphertext, EphemeralKey, Height, NoteCommitment, Nullifier, OutputIndex, PqLock,
    Script, SignedZatoshis, TransactionId, TransparentLock, Zatoshis,
};

/// A transaction within a block.
///
/// A transaction carries no position field. Its slot in the block — and so
/// whether it is the coinbase (position 0) — is a property of the
/// [`Block`](super::Block) that holds it, read from the order of
/// [`Block::transactions`](super::Block::transactions), never restated here.
/// A `Transaction` outside a block (a mempool transaction) has no position at
/// all, so there is no value to invent for one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transaction {
    /// Transaction id.
    ///
    /// NOTE: Transaction hash vs transaction ID
    /// - In pre V5 transactions this is the transaction hash (sha256 of serialized tx).
    /// - From V5 onwards this field is the transaction ID (as defined in [zip 224](https://github.com/zcash/zips/blob/main/zips/zip-0244.rst).
    pub txid: TransactionId,
    /// Transparent pool data.
    pub transparent: TransparentData,
    /// Sprout pool data: its JoinSplits' net value only, which the fee needs.
    pub sprout: SproutData,
    /// Sapling pool data.
    pub sapling: SaplingData,
    /// Orchard pool data.
    pub orchard: OrchardData,
    /// Ironwood pool data (NU6.3).
    ///
    /// Ironwood actions are structurally identical to Orchard actions, so the
    /// pool reuses [`OrchardData`] rather than duplicating the shape. It is a
    /// separate field, not merged into `orchard`: the two pools have separate
    /// commitment trees, separate value balances, and are independently
    /// selectable by the compact-block pool filter.
    pub ironwood: OrchardData,
    /// What only a v7 (ZIP 248) transaction carries; `None` for an earlier
    /// version.
    pub v7: Option<V7Data>,
}

impl Transaction {
    /// Each shielded pool's value balance, `None` where the transaction does
    /// not use the pool.
    pub fn pool_balances(&self) -> PoolBalances {
        let used = |unused: bool, balance: SignedZatoshis| (!unused).then_some(balance);
        PoolBalances {
            sprout: used(self.sprout.joinsplits == 0, self.sprout.value_balance),
            sapling: used(
                self.sapling.spends.is_empty() && self.sapling.outputs.is_empty(),
                self.sapling.value_balance,
            ),
            orchard: used(self.orchard.actions.is_empty(), self.orchard.value_balance),
            ironwood: used(
                self.ironwood.actions.is_empty(),
                self.ironwood.value_balance,
            ),
        }
    }
}

/// A transaction's per-pool value balances; `None` = pool not used.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PoolBalances {
    /// Sprout.
    pub sprout: Option<SignedZatoshis>,
    /// Sapling.
    pub sapling: Option<SignedZatoshis>,
    /// Orchard.
    pub orchard: Option<SignedZatoshis>,
    /// Ironwood (NU6.3).
    pub ironwood: Option<SignedZatoshis>,
}

/// What a v7 transaction carries beside its bundles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct V7Data {
    /// The value pool deltas no pool's value balance holds.
    pub deltas: ValuePoolDeltas,
    /// The coinbase bundle: present exactly in a coinbase transaction.
    pub coinbase: Option<CoinbaseBundle>,
}

/// A fee delta of the wrong sign for the fee a transaction pays.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("fee delta {0} of a non-coinbase transaction is positive")]
pub struct PositiveFeeDelta(pub i64);

impl V7Data {
    /// The fee the transaction pays: the negated fee delta, and nothing for
    /// a coinbase, whose fee delta is what its block collects (ZIP 248).
    pub fn fee_paid(&self) -> Result<Zatoshis, PositiveFeeDelta> {
        if self.coinbase.is_some() {
            return Ok(Zatoshis::ZERO);
        }
        let delta = self.deltas.fee.as_i64();
        delta
            .checked_neg()
            .and_then(|paid| u64::try_from(paid).ok())
            .and_then(|paid| Zatoshis::new(paid).ok())
            .ok_or(PositiveFeeDelta(delta))
    }
}

/// A v7 transaction's changes to its transparent value pool by the bundles
/// that are not shielded pools; zero where the transaction has no entry
/// (ZIP 248: a lookup of an absent key yields zero). The Sapling, Orchard and
/// Ironwood deltas are those pools' value balances.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ValuePoolDeltas {
    /// The transparent bundle: inputs less outputs, legacy and PQ.
    pub transparent: SignedZatoshis,
    /// The coinbase bundle: the subsidy less lockbox deposits and the NSM fee
    /// contribution. Not the subsidy, and it can be negative.
    pub coinbase: SignedZatoshis,
    /// The fee bundle: nonpositive, the fee paid; in a coinbase nonnegative,
    /// the block's collected fees.
    pub fee: SignedZatoshis,
    /// The ZIP 233 NSM field: nonpositive, the value removed from circulation.
    pub nsm: SignedZatoshis,
}

/// A v7 coinbase bundle (ZIP 248): what the coinbase input carried before v7.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoinbaseBundle {
    /// The height of the block the transaction is mined in.
    pub block_height: Height,
    /// The block subsidy.
    pub block_subsidy: Zatoshis,
    /// The part of the subsidy deposited into each lockbox, by lockbox
    /// identifier (0 deferred, 1 FDLDF); a lockbox with no deposit has no
    /// entry.
    pub lockbox_deposits: BTreeMap<u32, Zatoshis>,
    /// Data the miner chose.
    pub coinbase_data: Vec<u8>,
    /// The miner's signals, in ascending code order.
    pub miner_signals: Vec<MinerSignal>,
    /// The poll the signals answer: present exactly when there are signals.
    pub poll_digest: Option<[u8; 16]>,
}

/// One miner signal of a coinbase bundle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MinerSignal {
    /// The subject of the signal.
    pub signal_code: u8,
    /// The miner's level of support for it.
    pub level_of_support: u8,
}

/// Transparent pool data within a transaction.
///
/// Outputs share one outpoint index space, legacy first: legacy output `i`
/// is index `i`, PQ output `j` is index `outputs.len() + j` (ZIP 273). The
/// two input lists are each numbered from zero.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TransparentData {
    /// Legacy transparent inputs (spent outpoints).
    pub inputs: Vec<TransparentInput>,
    /// Legacy transparent outputs.
    pub outputs: Vec<TransparentOutput>,
    /// PQ inputs (v7): each spends a PQ output.
    pub pq_inputs: Vec<TransparentInput>,
    /// PQ outputs (v7).
    pub pq_outputs: Vec<PqOutput>,
}

impl TransparentData {
    /// The coin output `index` creates, in the one outpoint space both kinds
    /// share: legacy outputs first, then PQ outputs (ZIP 273).
    pub fn coin(&self, index: OutputIndex) -> Option<TransparentCoin> {
        let index = usize::try_from(index).ok()?;
        match self.outputs.get(index) {
            Some(output) => Some(TransparentCoin::Legacy(output.clone())),
            None => {
                let index = index.checked_sub(self.outputs.len())?;
                self.pq_outputs.get(index).copied().map(TransparentCoin::Pq)
            }
        }
    }

    /// Its PQ outputs with their outpoint indices: after the legacy outputs.
    pub fn pq_coins(&self) -> impl Iterator<Item = (OutputIndex, PqOutput)> + '_ {
        let legacy = self.outputs.iter().map(|_| None);
        let pq = self.pq_outputs.iter().copied().map(Some);
        (0..)
            .zip(legacy.chain(pq))
            .filter_map(|(index, output)| Some((index, output?)))
    }

    /// Every coin it creates with its outpoint index, in index order.
    pub fn coins(&self) -> impl Iterator<Item = (OutputIndex, TransparentCoin)> + '_ {
        let legacy = self.outputs.iter().cloned().map(TransparentCoin::Legacy);
        let pq = self.pq_outputs.iter().copied().map(TransparentCoin::Pq);
        (0..).zip(legacy.chain(pq))
    }
}

/// A transparent input: reference to a previous output being spent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransparentInput {
    /// Transaction containing the output being spent.
    pub prev_txid: TransactionId,
    /// Index of the output being spent.
    pub prev_index: OutputIndex,
}

/// A legacy transparent output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransparentOutput {
    /// Value in zatoshis.
    pub value: Zatoshis,
    /// Output script.
    pub script: Script,
}

/// A PQ transparent output (v7): a value under a PQ lock, with no script.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PqOutput {
    /// Value in zatoshis.
    pub value: Zatoshis,
    /// What it is locked to.
    pub lock: PqLock,
}

/// A transparent coin of either kind: what an outpoint names, where the kind
/// is not known from context. A legacy input spends only a legacy coin and a
/// PQ input only a PQ coin (ZIP 273).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransparentCoin {
    /// A legacy output.
    Legacy(TransparentOutput),
    /// A PQ output.
    Pq(PqOutput),
}

impl From<TransparentOutput> for TransparentCoin {
    fn from(output: TransparentOutput) -> Self {
        Self::Legacy(output)
    }
}

impl From<PqOutput> for TransparentCoin {
    fn from(output: PqOutput) -> Self {
        Self::Pq(output)
    }
}

impl TransparentCoin {
    /// Its value.
    pub fn value(&self) -> Zatoshis {
        match self {
            Self::Legacy(output) => output.value,
            Self::Pq(output) => output.value,
        }
    }

    /// What it is locked to.
    pub fn lock(&self) -> TransparentLock {
        match self {
            Self::Legacy(output) => TransparentLock::Script(output.script.clone()),
            Self::Pq(output) => TransparentLock::Pq(output.lock),
        }
    }
}

/// Sprout pool data within a transaction.
///
/// No notes or nullifiers: nothing Zaino serves scans Sprout. What remains is
/// the value its JoinSplits move, without which a transaction's fee cannot be
/// computed (a Sprout unshielding pays transparent outputs from the pool).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SproutData {
    /// JoinSplit descriptions in the transaction.
    pub joinsplits: u32,
    /// Net value balance (positive = value flows out of the pool), summed over
    /// the JoinSplits as `vpub_new - vpub_old`.
    pub value_balance: SignedZatoshis,
}

/// Sapling pool data within a transaction.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SaplingData {
    /// Sapling spends (nullifiers).
    pub spends: Vec<SaplingSpend>,
    /// Sapling outputs.
    pub outputs: Vec<SaplingOutput>,
    /// Net value balance (positive = value flows out of the pool).
    pub value_balance: SignedZatoshis,
}

/// A Sapling spend: the nullifier that marks a note as consumed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaplingSpend {
    /// Nullifier.
    pub nullifier: Nullifier,
}

/// A Sapling output: commitment + detection material.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaplingOutput {
    /// Note commitment (cmu).
    pub cmu: NoteCommitment,
    /// Ephemeral key for recipient detection.
    pub ephemeral_key: EphemeralKey,
    /// Compact ciphertext head (52 bytes, enough for scanning).
    pub enc_ciphertext: CompactCiphertext,
}

/// Orchard pool data within a transaction.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OrchardData {
    /// Orchard actions (each is both a spend and an output).
    pub actions: Vec<OrchardAction>,
    /// Net value balance (positive = value flows out of the pool).
    pub value_balance: SignedZatoshis,
}

/// An Orchard action: nullifier + commitment + detection material.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrchardAction {
    /// Nullifier.
    pub nullifier: Nullifier,
    /// Note commitment (cmx).
    pub cmx: NoteCommitment,
    /// Ephemeral key for recipient detection.
    pub ephemeral_key: EphemeralKey,
    /// Compact ciphertext head (52 bytes, enough for scanning).
    pub enc_ciphertext: CompactCiphertext,
}
