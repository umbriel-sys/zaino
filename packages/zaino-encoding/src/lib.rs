//! Non-validating decoder: zcash wire bytes → domain [`Block`] and
//! [`Transaction`], through a raw layer ([`raw`]) that keeps every field;
//! and the v7 encoder.
//!
//! Fields are sliced off the wire and curve points stay bytes: nothing is
//! decompressed or checked against a curve (D-66). Structure is enforced —
//! lengths, canonical CompactSize, known versions and bundle types, value
//! ranges, the coinbase height — so malformed input is a typed error, never
//! a panic.

#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::unreachable,
        clippy::todo,
        clippy::unimplemented,
        clippy::indexing_slicing,
        clippy::arithmetic_side_effects,
        clippy::string_slice,
        clippy::get_unwrap,
        clippy::let_underscore_must_use,
        let_underscore_drop
    )
)]

pub mod accounting;
mod digest;
mod encode;
pub mod raw;
mod reader;
mod render;
#[cfg(test)]
mod render_tests;
#[cfg(test)]
mod tests;
mod v7;
#[cfg(test)]
mod v7_tests;

use zaino_primitives::types::{
    Block, BlockCommitments, BlockError, BlockHash, BlockHeader, CoinbaseBundle, CompactCiphertext,
    CompactDifficulty, CompactDifficultyError, EphemeralKey, EquihashSolution, Height,
    HeightOverflow, MerkleRoot, MinerSignal, NoteCommitment, Nullifier, OrchardAction, OrchardData,
    PqLock, PqOutput, SaplingData, SaplingOutput, SaplingSpend, Script, ShieldedPool,
    SignedZatoshis, SignedZatoshisOverflow, SproutData, Transaction, TransactionId,
    TransparentData, TransparentInput, TransparentOutput, V7Data, ValuePoolDeltas, Zatoshis,
    ZatoshisOverflow,
};

use digest::sha256d;
use raw::{RawInput, RawOrchard, RawTransaction, MIN_TX_LEN};
#[cfg(test)]
use raw::{
    ACTION_LEN, BCTV14_PROOF_LEN, SIGNATURE_LEN, SPEND_V4_LEN, SPROUT_BRANCH_ID, V3_GROUP_ID,
    V4_GROUP_ID, V5_GROUP_ID, V6_GROUP_ID,
};
use reader::Reader;

pub use digest::DigestError;
pub use encode::{CoinbaseAmounts, CompactSizeOverflow, EncodeError};
pub use render::{render_transaction, script_pub_key, Placement, Prevout, RenderError};
pub use v7::{bundle_type, BundleMap, MAX_COINBASE_DATA_LEN, PQ_FORMAT, PQ_SCHEME};

const MIN_COINBASE_SCRIPT_LEN: usize = 2;
const MAX_COINBASE_SCRIPT_LEN: usize = 100;

/// The genesis coinbase script, which predates BIP 34 and carries no height.
pub const GENESIS_COINBASE_SCRIPT_SIG: [u8; 77] = [
    4, 255, 255, 7, 31, 1, 4, 69, 90, 99, 97, 115, 104, 48, 98, 57, 99, 52, 101, 101, 102, 56, 98,
    55, 99, 99, 52, 49, 55, 101, 101, 53, 48, 48, 49, 101, 51, 53, 48, 48, 57, 56, 52, 98, 54, 102,
    101, 97, 51, 53, 54, 56, 51, 97, 55, 99, 97, 99, 49, 52, 49, 97, 48, 52, 51, 99, 52, 50, 48,
    54, 52, 56, 51, 53, 100, 51, 52,
];

/// Errors from [`parse_block`], [`parse_transaction`] and
/// [`RawTransaction::parse`].
#[derive(Debug, Clone, thiserror::Error)]
pub enum DecodeError {
    /// Input ended inside a field.
    #[error("truncated: {needed} bytes needed at offset {offset}")]
    Truncated {
        /// Where the field starts.
        offset: usize,
        /// The field's length.
        needed: usize,
    },
    /// A CompactSize encoded in more bytes than its value needs.
    #[error("non-canonical CompactSize at offset {0}")]
    NonCanonicalCompactSize(usize),
    /// A CompactSize above the protocol maximum.
    #[error("CompactSize {0} exceeds the protocol maximum")]
    CompactSizeTooLarge(u64),
    /// A count whose items cannot fit in the remaining bytes.
    #[error("count {count} at offset {offset} exceeds the {remaining} bytes left")]
    CountExceedsData {
        /// Where the count starts.
        offset: usize,
        /// The count read.
        count: u64,
        /// Bytes left after it.
        remaining: usize,
    },
    /// Bytes after the last transaction.
    #[error("{0} trailing bytes")]
    TrailingBytes(usize),
    /// Input larger than the maximum block size.
    #[error("{0} bytes exceeds the maximum block size")]
    BlockTooLarge(usize),
    /// A block version below 4 or with the high bit set.
    #[error("invalid block version {0}")]
    BlockVersion(u32),
    /// An Equihash solution of neither defined length.
    #[error("Equihash solution of {0} bytes")]
    SolutionLength(u64),
    /// A transaction version no format defines.
    #[error("unknown transaction version {0}")]
    TxVersion(u32),
    /// An overwintered version whose version group does not match it.
    #[error("version group {group:#010x} does not match transaction version {version}")]
    VersionGroup {
        /// The version read.
        version: u32,
        /// The version group read.
        group: u32,
    },
    /// A coinbase script outside BIP 34's encoding.
    #[error("coinbase script: {0}")]
    CoinbaseScript(&'static str),
    /// The first transaction is not a coinbase.
    #[error("block has no coinbase height")]
    NoCoinbaseHeight,
    /// A pre-v7 coinbase transaction with Sapling spends.
    #[error("coinbase transaction has Sapling spends")]
    CoinbaseSaplingSpend,
    /// A v4 Sapling value balance with no spends or outputs to carry it.
    #[error("non-zero Sapling value balance without Sapling spends or outputs")]
    UnbalancedEmptySapling,
    /// A transparent, JoinSplit, lockbox or subsidy value above the money
    /// supply.
    #[error("value: {0}")]
    Value(#[from] ZatoshisOverflow),
    /// A value balance or value pool delta whose magnitude exceeds the money
    /// supply.
    #[error("value balance: {0}")]
    ValueBalance(#[from] SignedZatoshisOverflow),
    /// A coinbase height above the protocol maximum.
    #[error("height: {0}")]
    Height(#[from] HeightOverflow),
    /// Header nBits outside the compact difficulty acceptance set.
    #[error("nBits: {0}")]
    Difficulty(#[from] CompactDifficultyError),
    /// A v5–v7 consensus branch id no network upgrade defines.
    #[error("unknown consensus branch id {0:#010x}")]
    BranchId(u32),
    /// A v6 transaction under a branch before NU6.3.
    #[error("v6 transaction under pre-NU6.3 branch id {0:#010x}")]
    V6BeforeNu6_3(u32),
    /// A v7 transaction under a branch before NU8.
    #[error("v7 transaction under pre-NU8 branch id {0:#010x}")]
    V7BeforeNu8(u32),
    /// A non-empty bundle under a branch before its pool activates.
    #[error("{pool} bundle under branch id {branch:#010x}, before the pool activates")]
    PoolInactive {
        /// The bundle's pool.
        pool: ShieldedPool,
        /// The transaction's branch id.
        branch: u32,
    },
    /// Reserved flag bits set.
    #[error("{pool} flags {flags:#04x} set reserved bits")]
    Flags {
        /// The bundle's pool.
        pool: ShieldedPool,
        /// The flag byte read.
        flags: u8,
    },
    /// A v7 bundle type no upgrade defines, or one its map may not hold.
    #[error("bundle type {bundle_type} in {map}")]
    BundleType {
        /// The map it was read from.
        map: BundleMap,
        /// The type read.
        bundle_type: u64,
    },
    /// A v7 bundle variant other than 0, the only one defined.
    #[error("bundle type {bundle_type} has undefined variant {variant}")]
    BundleVariant {
        /// The bundle's type.
        bundle_type: u8,
        /// The variant read.
        variant: u64,
    },
    /// A v7 map whose bundle types are not strictly ascending.
    #[error("bundle type {bundle_type} out of order in {map}")]
    BundleOrder {
        /// The map.
        map: BundleMap,
        /// The entry at fault.
        bundle_type: u8,
    },
    /// A v7 value pool delta of zero, which has no entry.
    #[error("zero value pool delta for bundle type {0}")]
    ZeroDelta(u8),
    /// v7 authorizing data for a bundle with no effecting data.
    #[error("authorizing data for bundle type {0}, which has no effecting data")]
    AuthWithoutEffect(u8),
    /// A v7 payload its bundle does not consume exactly.
    #[error("bundle type {bundle_type} declares {declared} bytes and reads {consumed}")]
    BundleLength {
        /// The bundle's type.
        bundle_type: u8,
        /// `nBundleDataLen`.
        declared: usize,
        /// The bytes the bundle's fields take.
        consumed: usize,
    },
    /// A v7 effecting bundle with nothing in it, which is not encoded.
    #[error("bundle type {0} is empty")]
    EmptyBundle(u8),
    /// v7 transparent authorizing data without an input of either kind.
    #[error("transparent authorizing data without inputs")]
    TransparentAuthWithoutInputs,
    /// A v7 `sighashInfo` of no bytes: it names no sighash variant.
    #[error("empty sighashInfo")]
    EmptySighashInfo,
    /// A v7 `sighashInfo` of sighash variant 0 with associated data, which
    /// that variant does not have.
    #[error("sighash variant 0 with {0} bytes of associated data")]
    SighashAssociatedData(usize),
    /// A PQ input naming the null outpoint.
    #[error("PQ input names the null outpoint")]
    PqNullOutpoint,
    /// A PQ output of a format and scheme no upgrade defines.
    #[error("undefined PQ output format {format}, scheme {scheme}")]
    PqLock {
        /// The format byte.
        format: u8,
        /// The scheme byte.
        scheme: u8,
    },
    /// v7 Orchard-shaped proofs of the wrong length for the bundle's actions.
    #[error("bundle type {bundle_type}: {size} proof bytes for {actions} actions")]
    OrchardProofSize {
        /// The bundle's type.
        bundle_type: u8,
        /// Its actions.
        actions: usize,
        /// `sizeProofsOrchard`.
        size: usize,
    },
    /// A v7 coinbase bundle outside its encoding rules.
    #[error("coinbase bundle: {0}")]
    Coinbase(&'static str),
    /// A count or sum past what its domain type holds.
    #[error("{0} out of range")]
    OutOfRange(&'static str),
    /// The transaction's id could not be computed.
    #[error("digest: {0}")]
    Digest(#[from] DigestError),
    /// The parts did not form a block.
    #[error("block: {0}")]
    Block(#[from] BlockError),
    /// The header's merkle root is not the root of the block's txids.
    #[error("merkle root does not commit to the block's txids")]
    MerkleRoot,
    /// A field element encoded at or above its field's modulus.
    #[error("non-canonical {0}")]
    NonCanonical(&'static str),
}

/// Parse a zcash-serialized transaction, structure only: for bytes a
/// validator has verified.
pub fn parse_transaction(bytes: &[u8]) -> Result<Transaction, DecodeError> {
    let mut r = Reader::new(bytes);
    let parsed = read_transaction(&mut r, false)?;
    r.finish()?;
    Ok(parsed.transaction)
}

/// Every anchor, note commitment and Orchard-shaped nullifier in `raw` is a
/// canonical field element (no point is decompressed).
fn check_fields(raw: &RawTransaction<'_>) -> Result<(), DecodeError> {
    fn canonical(is_some: bool, field: &'static str) -> Result<(), DecodeError> {
        match is_some {
            true => Ok(()),
            false => Err(DecodeError::NonCanonical(field)),
        }
    }
    use orchard::note::{ExtractedNoteCommitment as Cmx, Nullifier};
    use sapling_crypto::note::ExtractedNoteCommitment as Cmu;
    let sapling = &raw.sapling;
    let anchors = sapling.spends.iter().filter_map(|spend| spend.anchor);
    let shared = sapling.auth.as_ref().and_then(|auth| auth.anchor);
    for anchor in anchors.chain(shared) {
        let anchor = sapling_crypto::Anchor::from_bytes(anchor);
        canonical(anchor.is_some().into(), "Sapling anchor")?;
    }
    for output in &sapling.outputs {
        let cmu = Cmu::from_bytes(&output.note.cm);
        canonical(cmu.is_some().into(), "Sapling note commitment")?;
    }
    for bundle in raw.orchard.iter().chain(raw.ironwood.iter()) {
        // a v7 bundle without authorizing data has no anchor
        if let Some(auth) = &bundle.auth {
            let anchor = orchard::Anchor::from_bytes(auth.anchor);
            canonical(anchor.is_some().into(), "Orchard anchor")?;
        }
        for action in &bundle.actions {
            let nullifier = Nullifier::from_bytes(&action.nullifier);
            canonical(nullifier.is_some().into(), "Orchard nullifier")?;
            let cmx = Cmx::from_bytes(&action.note.cm);
            canonical(cmx.is_some().into(), "Orchard note commitment")?;
        }
    }
    Ok(())
}

/// Parse a zcash-serialized block: its structure, and with `light` also the
/// header's merkle root over the txids and every anchor, note commitment
/// and Orchard-shaped nullifier as a canonical field element.
pub fn parse_block(bytes: &[u8], light: bool) -> Result<Block, DecodeError> {
    let size = match u32::try_from(bytes.len()) {
        Ok(size) if u64::from(size) <= zaino_consensus::MAX_BLOCK_BYTES => size,
        _ => return Err(DecodeError::BlockTooLarge(bytes.len())),
    };
    let mut r = Reader::new(bytes);
    let header = read_header(&mut r)?;
    let count = r.count(MIN_TX_LEN)?;
    let mut transactions = Vec::with_capacity(count);
    let mut height = None;
    for index in 0..count {
        let parsed = read_transaction(&mut r, light)?;
        if index == 0 {
            height = parsed.coinbase_height;
        }
        transactions.push(parsed.transaction);
    }
    r.finish()?;
    let height = height.ok_or(DecodeError::NoCoinbaseHeight)?;
    if light {
        let txids = transactions.iter().map(|tx| tx.txid.into());
        if <[u8; 32]>::from(MerkleRoot::of(txids)) != header.merkle_root {
            return Err(DecodeError::MerkleRoot);
        }
    }
    Ok(Block::try_new(
        header.into_header(height),
        transactions,
        size,
    )?)
}

/// Header fields, before the coinbase supplies the height.
struct RawHeader {
    hash: [u8; 32],
    version: u32,
    prev_hash: [u8; 32],
    merkle_root: [u8; 32],
    block_commitments: [u8; 32],
    time: u32,
    bits: CompactDifficulty,
    nonce: [u8; 32],
    solution: EquihashSolution,
}

impl RawHeader {
    fn into_header(self, height: Height) -> BlockHeader {
        BlockHeader {
            hash: BlockHash::from(self.hash),
            version: self.version,
            prev_hash: BlockHash::from(self.prev_hash),
            height,
            time: self.time,
            merkle_root: MerkleRoot::from(self.merkle_root),
            block_commitments: BlockCommitments::from(self.block_commitments),
            bits: self.bits,
            nonce: self.nonce,
            solution: self.solution,
        }
    }
}

fn read_header(r: &mut Reader<'_>) -> Result<RawHeader, DecodeError> {
    let start = r.pos();
    let version = r.u32()?;
    if version & 0x8000_0000 != 0 || version < 4 {
        return Err(DecodeError::BlockVersion(version));
    }
    let prev_hash = r.array()?;
    let merkle_root = r.array()?;
    let block_commitments = r.array()?;
    let time = r.u32()?;
    let bits = CompactDifficulty::try_from_bits(r.u32()?)?;
    let nonce = r.array()?;
    let solution = match r.compact_size()? {
        1344 => EquihashSolution::Standard(r.array()?),
        36 => EquihashSolution::Regtest(r.array()?),
        other => return Err(DecodeError::SolutionLength(other)),
    };
    Ok(RawHeader {
        hash: sha256d(r.since(start)?),
        version,
        prev_hash,
        merkle_root,
        block_commitments,
        time,
        bits,
        nonce,
        solution,
    })
}

/// CompactSize(1344), the standard Equihash solution's length prefix.
const STANDARD_SOLUTION_PREFIX: [u8; 3] = [0xfd, 0x40, 0x05];
/// CompactSize(36), the regtest solution's.
const REGTEST_SOLUTION_PREFIX: u8 = 36;

/// The consensus encoding of `header`: the bytes its hash commits to
/// (1,487 with a standard solution).
pub fn encode_header(header: &BlockHeader) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend(header.version.to_le_bytes());
    out.extend(<[u8; 32]>::from(header.prev_hash));
    out.extend(<[u8; 32]>::from(header.merkle_root));
    out.extend(<[u8; 32]>::from(header.block_commitments));
    out.extend(header.time.to_le_bytes());
    out.extend(header.bits.as_bits().to_le_bytes());
    out.extend(header.nonce);
    match &header.solution {
        EquihashSolution::Standard(_) => out.extend(STANDARD_SOLUTION_PREFIX),
        EquihashSolution::Regtest(_) => out.push(REGTEST_SOLUTION_PREFIX),
    }
    out.extend(header.solution.as_bytes());
    out
}

struct ParsedTransaction {
    transaction: Transaction,
    /// The height a coinbase carries: a v7 coinbase bundle's, or the one a
    /// leading pre-v7 coinbase input encodes.
    coinbase_height: Option<Height>,
}

/// One transaction; `check_fields` also runs [`check_fields`] on it.
fn read_transaction(
    r: &mut Reader<'_>,
    check_fields: bool,
) -> Result<ParsedTransaction, DecodeError> {
    let raw = raw::read(r)?;
    if check_fields {
        self::check_fields(&raw)?;
    }
    Ok(ParsedTransaction {
        coinbase_height: check_coinbase(&raw)?,
        transaction: to_domain(&raw)?,
    })
}

/// The height a coinbase carries. A v7 transaction is a coinbase by its
/// coinbase bundle. Before v7, the rules zebra applies at parse time: every
/// coinbase input's script encodes a height, and a coinbase spends no
/// Sapling notes; the height is a leading coinbase input's.
fn check_coinbase(raw: &RawTransaction<'_>) -> Result<Option<Height>, DecodeError> {
    if let Some(v7) = &raw.v7 {
        let height = v7.coinbase.as_ref().map(|coinbase| coinbase.block_height);
        return Ok(height.map(Height::try_from).transpose()?);
    }
    let mut leading = None;
    for (index, input) in raw.inputs.iter().enumerate() {
        if input.is_null_prevout() {
            // every input before v7 carries its script
            let script = input.script;
            let script = script.ok_or(DecodeError::CoinbaseScript("absent"))?;
            let height = coinbase_height(script)?;
            if index == 0 {
                leading = Some(height);
            }
        }
    }
    if raw.is_coinbase() && !raw.sapling.spends.is_empty() {
        return Err(DecodeError::CoinbaseSaplingSpend);
    }
    Ok(leading)
}

/// The BIP 34 height a coinbase script encodes; genesis carries none and is 0.
///
/// Accepts exactly the minimal encodings: `OP_1..OP_16`, or a push of 1–5
/// bytes holding a minimal little-endian script number above 16.
fn coinbase_height(script: &[u8]) -> Result<Height, DecodeError> {
    if script == GENESIS_COINBASE_SCRIPT_SIG {
        return Ok(Height::try_from(0)?);
    }
    if !(MIN_COINBASE_SCRIPT_LEN..=MAX_COINBASE_SCRIPT_LEN).contains(&script.len()) {
        return Err(DecodeError::CoinbaseScript("length outside 2..=100"));
    }
    let non_canonical = DecodeError::CoinbaseScript("non-canonical height encoding");
    let (&first, rest) = script
        .split_first()
        .ok_or(DecodeError::CoinbaseScript("empty"))?;
    let height = match first {
        op_n @ 0x51..=0x60 => u64::from(op_n.saturating_sub(0x50)),
        len @ 1..=5 => {
            let bytes = rest
                .get(..usize::from(len))
                .ok_or(DecodeError::CoinbaseScript("height push truncated"))?;
            let (&msb, lower) = bytes.split_last().ok_or(non_canonical.clone())?;
            let minimal =
                msb & 0x80 == 0 && (msb != 0 || lower.last().is_some_and(|byte| byte & 0x80 != 0));
            let mut le = [0u8; 8];
            for (dst, src) in le.iter_mut().zip(bytes) {
                *dst = *src;
            }
            let value = u64::from_le_bytes(le);
            // Heights 0..=16 have opcodes of their own.
            if !minimal || value <= 16 {
                return Err(non_canonical);
            }
            value
        }
        _ => return Err(DecodeError::CoinbaseScript("invalid height prefix")),
    };
    let height =
        u32::try_from(height).map_err(|_| DecodeError::CoinbaseScript("height overflow"))?;
    Ok(Height::try_from(height)?)
}

fn spent(input: &RawInput<'_>) -> TransparentInput {
    TransparentInput {
        prev_txid: TransactionId::from(input.prev_txid),
        prev_index: input.prev_index,
    }
}

fn to_domain(raw: &RawTransaction<'_>) -> Result<Transaction, DecodeError> {
    let inputs = raw
        .inputs
        .iter()
        // a pre-v7 coinbase input spends nothing; v7 has no such input
        .filter(|input| raw.v7.is_some() || !input.is_null_prevout())
        .map(spent)
        .collect();
    let outputs = raw
        .outputs
        .iter()
        .map(|output| {
            Ok(TransparentOutput {
                value: Zatoshis::new(output.value)?,
                script: Script::new(output.script.to_vec()),
            })
        })
        .collect::<Result<_, DecodeError>>()?;
    let pq_outputs = raw
        .pq_outputs
        .iter()
        .map(|output| {
            Ok(PqOutput {
                value: Zatoshis::new(output.value)?,
                lock: PqLock {
                    format: output.format,
                    scheme: output.scheme,
                    commitment: output.commitment,
                },
            })
        })
        .collect::<Result<_, DecodeError>>()?;
    // in v7 a pool's balance is its value pool delta, bundle or not
    let balance = |bundle_type: u8, pre_v7: i64| {
        let value = raw.v7.as_ref().map_or(pre_v7, |v7| v7.delta(bundle_type));
        SignedZatoshis::try_new(value)
    };
    let orchard_balance =
        |bundle: &Option<RawOrchard<'_>>| bundle.as_ref().map_or(0, |bundle| bundle.value_balance);
    Ok(Transaction {
        txid: TransactionId::from(raw.txid()?),
        transparent: TransparentData {
            inputs,
            outputs,
            pq_inputs: raw.pq_inputs.iter().map(spent).collect(),
            pq_outputs,
        },
        sprout: SproutData {
            joinsplits: u32::try_from(raw.sprout.joinsplits.len())
                .map_err(|_| DecodeError::OutOfRange("JoinSplit count"))?,
            value_balance: SignedZatoshis::try_new(
                raw.sprout
                    .value_balance()
                    .and_then(|balance| i64::try_from(balance).ok())
                    .ok_or(DecodeError::OutOfRange("Sprout value balance"))?,
            )?,
        },
        sapling: SaplingData {
            spends: raw
                .sapling
                .spends
                .iter()
                .map(|spend| SaplingSpend {
                    nullifier: Nullifier::from(spend.nullifier),
                })
                .collect(),
            outputs: raw
                .sapling
                .outputs
                .iter()
                .map(|output| SaplingOutput {
                    cmu: NoteCommitment::from(output.note.cm),
                    ephemeral_key: EphemeralKey::from(output.note.epk),
                    enc_ciphertext: CompactCiphertext::from(output.note.enc_compact),
                })
                .collect(),
            value_balance: balance(bundle_type::SAPLING, raw.sapling.value_balance)?,
        },
        orchard: OrchardData {
            actions: actions(raw.orchard.as_ref()),
            value_balance: balance(bundle_type::ORCHARD, orchard_balance(&raw.orchard))?,
        },
        ironwood: OrchardData {
            actions: actions(raw.ironwood.as_ref()),
            value_balance: balance(bundle_type::IRONWOOD, orchard_balance(&raw.ironwood))?,
        },
        v7: raw.v7.as_ref().map(v7_data).transpose()?,
    })
}

fn actions(bundle: Option<&RawOrchard<'_>>) -> Vec<OrchardAction> {
    let actions = bundle.into_iter().flat_map(|bundle| &bundle.actions);
    actions
        .map(|action| OrchardAction {
            nullifier: Nullifier::from(action.nullifier),
            cmx: NoteCommitment::from(action.note.cm),
            ephemeral_key: EphemeralKey::from(action.note.epk),
            enc_ciphertext: CompactCiphertext::from(action.note.enc_compact),
        })
        .collect()
}

fn v7_data(v7: &raw::RawV7<'_>) -> Result<V7Data, DecodeError> {
    let delta = |bundle_type| SignedZatoshis::try_new(v7.delta(bundle_type));
    let coinbase = |coinbase: &raw::RawCoinbase<'_>| {
        Ok::<_, DecodeError>(CoinbaseBundle {
            block_height: Height::try_from(coinbase.block_height)?,
            block_subsidy: Zatoshis::new(coinbase.block_subsidy)?,
            lockbox_deposits: coinbase
                .lockbox_deposits
                .iter()
                .map(|(id, value)| Ok((*id, Zatoshis::new(*value)?)))
                .collect::<Result<_, DecodeError>>()?,
            coinbase_data: coinbase.coinbase_data.to_vec(),
            miner_signals: coinbase
                .miner_signals
                .iter()
                .map(|(signal_code, level_of_support)| MinerSignal {
                    signal_code: *signal_code,
                    level_of_support: *level_of_support,
                })
                .collect(),
            poll_digest: coinbase.poll_digest,
        })
    };
    Ok(V7Data {
        deltas: ValuePoolDeltas {
            transparent: delta(bundle_type::TRANSPARENT)?,
            coinbase: delta(bundle_type::COINBASE)?,
            fee: delta(bundle_type::FEE)?,
            nsm: delta(bundle_type::NSM)?,
        },
        coinbase: v7.coinbase.as_ref().map(coinbase).transpose()?,
    })
}
