//! The raw layer: every field of a transaction of any version, as it is on
//! the wire. Curve points, proofs and signatures stay bytes.

use zaino_primitives::types::{ShieldedPool, Zatoshis};

use super::reader::Reader;
use super::{v7, DecodeError};

pub(super) const V3_GROUP_ID: u32 = 0x03C4_8270;
pub(super) const V4_GROUP_ID: u32 = 0x892F_2085;
pub(super) const V5_GROUP_ID: u32 = 0x26A7_270A;
pub(super) const V6_GROUP_ID: u32 = 0xD884_B698;
/// The v7 version group (ZIP 280).
pub const V7_GROUP_ID: u32 = 0x8787_A320;

pub(super) const GROTH_PROOF_LEN: usize = 192;
pub(super) const BCTV14_PROOF_LEN: usize = 296;
pub(super) const SIGNATURE_LEN: usize = 64;

/// Smallest encodings, bounding CompactSize counts against the bytes left.
pub(super) const MIN_TX_LEN: usize = 10;
const MIN_INPUT_LEN: usize = 41;
pub(super) const MIN_OUTPUT_LEN: usize = 9;
/// v4 spend: cv, anchor, nullifier, rk, proof, spendAuthSig.
pub(super) const SPEND_V4_LEN: usize = 384;
/// v5 spend prefix: cv, nullifier, rk.
pub(super) const SPEND_V5_LEN: usize = 96;
/// v5 output prefix: cv, cmu, epk, encCiphertext, outCiphertext.
pub(super) const OUTPUT_V5_LEN: usize = 756;
/// v4 output: the v5 prefix and its proof.
const OUTPUT_V4_LEN: usize = 948;
/// Orchard-shaped action: cv, nullifier, rk, cmx, epk, encCiphertext, outCiphertext.
pub(super) const ACTION_LEN: usize = 820;
/// JoinSplit without its proof.
const JOINSPLIT_FIXED_LEN: usize = 1506;
/// One JoinSplit note ciphertext.
const JOINSPLIT_CIPHERTEXT_LEN: usize = 601;

/// Sprout's branch id, which `zcash_protocol` also accepts on the wire.
pub(super) const SPROUT_BRANCH_ID: u32 = 0;

/// Orchard-shaped flags: spends and outputs enabled.
const FLAGS_SPENDS_OUTPUTS: u8 = 0b0000_0011;
/// Ironwood's `enableCrossAddress`; reserved in Orchard before v7.
const FLAG_CROSS_ADDRESS: u8 = 0b0000_0100;

/// Transaction formats, keyed by version and version group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TxVersion {
    /// Pre-Overwinter; JoinSplits from version 2.
    Sprout {
        /// Version 2 or later.
        joinsplits: bool,
    },
    /// Overwinter.
    V3,
    /// Sapling.
    V4,
    /// NU5 (ZIP 225).
    V5,
    /// NU6.3 (ZIP 229).
    V6,
    /// NU8 (ZIP 248).
    V7,
}

/// A transparent input. In v7 its script is authorizing data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawInput<'a> {
    /// The transaction whose output it spends.
    pub prev_txid: [u8; 32],
    /// That output's index.
    pub prev_index: u32,
    /// The sequence number.
    pub sequence: u32,
    /// The input script; `None` in a v7 transaction without transparent
    /// authorizing data.
    pub script: Option<&'a [u8]>,
    /// v7 `sighashInfo`; `None` before v7 and where `script` is.
    pub sighash_info: Option<&'a [u8]>,
}

impl RawInput<'_> {
    /// Whether it names the null outpoint, as a pre-v7 coinbase input does.
    pub fn is_null_prevout(&self) -> bool {
        self.prev_txid == [0; 32] && self.prev_index == u32::MAX
    }
}

/// A legacy transparent output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawOutput<'a> {
    /// The value field, as read.
    pub value: u64,
    /// The output script.
    pub script: &'a [u8],
}

/// A PQ transparent output (v7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawPqOutput {
    /// The value field, as read.
    pub value: u64,
    /// The format byte.
    pub format: u8,
    /// The scheme byte.
    pub scheme: u8,
    /// The commitment to the spending script.
    pub commitment: [u8; 32],
}

/// One JoinSplit description.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawJoinSplit<'a> {
    /// Value entering the JoinSplit from the transparent pool.
    pub vpub_old: u64,
    /// Value leaving it to the transparent pool.
    pub vpub_new: u64,
    /// The Sprout anchor.
    pub anchor: [u8; 32],
    /// The two nullifiers.
    pub nullifiers: [[u8; 32]; 2],
    /// The two note commitments.
    pub commitments: [[u8; 32]; 2],
    /// The ephemeral key.
    pub ephemeral_key: [u8; 32],
    /// The random seed.
    pub random_seed: [u8; 32],
    /// The two MACs.
    pub macs: [[u8; 32]; 2],
    /// The proof: BCTV14 (296 bytes) before v4, Groth16 (192) in v4.
    pub proof: &'a [u8],
    /// The two note ciphertexts, 601 bytes each.
    pub ciphertexts: [&'a [u8]; 2],
}

/// A transaction's JoinSplits and their signature.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RawSprout<'a> {
    /// The JoinSplit descriptions.
    pub joinsplits: Vec<RawJoinSplit<'a>>,
    /// `joinSplitPubKey`, present with JoinSplits.
    pub pub_key: Option<[u8; 32]>,
    /// `joinSplitSig`, present with JoinSplits.
    pub sig: Option<&'a [u8]>,
}

impl RawSprout<'_> {
    /// The JoinSplits' net value (`vpub_new - vpub_old`, summed).
    pub fn value_balance(&self) -> i128 {
        // each value is at most the money supply, so an i128 sum cannot overflow
        self.joinsplits
            .iter()
            .map(|joinsplit| {
                i128::from(joinsplit.vpub_new).saturating_sub(i128::from(joinsplit.vpub_old))
            })
            .fold(0i128, i128::saturating_add)
    }
}

/// A signature: 64 bytes, in v7 behind its `sighashInfo`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawSignature<'a> {
    /// v7 `sighashInfo`; `None` before v7.
    pub sighash_info: Option<&'a [u8]>,
    /// The signature.
    pub signature: &'a [u8],
}

/// A Sapling spend description's effecting fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawSpend<'a> {
    /// The value commitment.
    pub cv: &'a [u8],
    /// v4's per-spend anchor; later versions share one.
    pub anchor: Option<[u8; 32]>,
    /// The nullifier.
    pub nullifier: [u8; 32],
    /// The randomized validating key.
    pub rk: &'a [u8],
}

/// Note commitment, ephemeral key, and ciphertexts, as Sapling outputs and
/// Orchard-shaped actions share them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawNote<'a> {
    /// The note commitment (`cmu` or `cmx`).
    pub cm: [u8; 32],
    /// The ephemeral key.
    pub epk: [u8; 32],
    /// `encCiphertext[..52]`.
    pub enc_compact: [u8; 52],
    /// `encCiphertext[52..564]`.
    pub enc_memo: &'a [u8],
    /// `encCiphertext[564..]`.
    pub enc_tail: &'a [u8],
    /// `outCiphertext`.
    pub out: &'a [u8],
}

/// A Sapling output description's effecting fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawSaplingOutput<'a> {
    /// The value commitment.
    pub cv: &'a [u8],
    /// The note fields.
    pub note: RawNote<'a>,
}

/// A Sapling bundle's proofs and signatures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawSaplingAuth<'a> {
    /// The shared anchor (v5 on), present with spends.
    pub anchor: Option<[u8; 32]>,
    /// One proof per spend.
    pub spend_proofs: Vec<&'a [u8]>,
    /// One signature per spend.
    pub spend_sigs: Vec<RawSignature<'a>>,
    /// One proof per output.
    pub output_proofs: Vec<&'a [u8]>,
    /// The binding signature.
    pub binding_sig: RawSignature<'a>,
}

/// A transaction's Sapling data.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RawSapling<'a> {
    /// The spends.
    pub spends: Vec<RawSpend<'a>>,
    /// The outputs.
    pub outputs: Vec<RawSaplingOutput<'a>>,
    /// The value balance: zero without spends or outputs before v7; in v7
    /// the Sapling value pool delta.
    pub value_balance: i64,
    /// Proofs and signatures: present with spends or outputs before v7; in
    /// v7 exactly when the transaction carries Sapling authorizing data.
    pub auth: Option<RawSaplingAuth<'a>>,
}

impl RawSapling<'_> {
    /// Neither spends nor outputs.
    pub fn is_empty(&self) -> bool {
        self.spends.is_empty() && self.outputs.is_empty()
    }
}

/// An Orchard-shaped action's effecting fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawAction<'a> {
    /// The value commitment.
    pub cv: &'a [u8],
    /// The nullifier.
    pub nullifier: [u8; 32],
    /// The randomized validating key.
    pub rk: &'a [u8],
    /// The note fields.
    pub note: RawNote<'a>,
}

/// An Orchard or Ironwood bundle's anchor, proofs and signatures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawOrchardAuth<'a> {
    /// The anchor.
    pub anchor: [u8; 32],
    /// The aggregated proofs.
    pub proofs: &'a [u8],
    /// One signature per action.
    pub spend_sigs: Vec<RawSignature<'a>>,
    /// The binding signature.
    pub binding_sig: RawSignature<'a>,
}

/// A non-empty Orchard or Ironwood bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawOrchard<'a> {
    /// The actions.
    pub actions: Vec<RawAction<'a>>,
    /// The flag byte.
    pub flags: u8,
    /// The value balance; in v7 the pool's value pool delta.
    pub value_balance: i64,
    /// Always present before v7; in v7 exactly when the transaction carries
    /// the bundle's authorizing data.
    pub auth: Option<RawOrchardAuth<'a>>,
}

/// One `mValuePoolDeltas` entry (v7). Its variant is 0: no other is defined.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawDelta {
    /// The bundle type.
    pub bundle_type: u8,
    /// The bundle's change to the transparent value pool; never zero.
    pub value: i64,
}

/// A v7 coinbase bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawCoinbase<'a> {
    /// The block height, at least 1.
    pub block_height: u32,
    /// The block subsidy.
    pub block_subsidy: u64,
    /// `(lockboxId, value)` in strictly ascending identifier order.
    pub lockbox_deposits: Vec<(u32, u64)>,
    /// Data the miner chose, at most 94 bytes.
    pub coinbase_data: &'a [u8],
    /// `(signalCode, levelOfSupport)` in strictly ascending code order.
    pub miner_signals: Vec<(u8, u8)>,
    /// Present exactly when there are signals.
    pub poll_digest: Option<[u8; 16]>,
}

/// What only a v7 transaction carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawV7<'a> {
    /// `mValuePoolDeltas`, in strictly ascending bundle type order.
    pub deltas: Vec<RawDelta>,
    /// The coinbase bundle.
    pub coinbase: Option<RawCoinbase<'a>>,
}

impl RawV7<'_> {
    /// The delta of `bundle_type`: zero without an entry (ZIP 248).
    pub fn delta(&self, bundle_type: u8) -> i64 {
        self.deltas
            .iter()
            .find(|delta| delta.bundle_type == bundle_type)
            .map_or(0, |delta| delta.value)
    }
}

/// A transaction of any version, field by field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawTransaction<'a> {
    /// Its encoding.
    pub bytes: &'a [u8],
    /// Its format.
    pub version: TxVersion,
    /// The header word: the version number and `fOverwintered`.
    pub header: u32,
    /// The version group, from v3.
    pub version_group_id: Option<u32>,
    /// The consensus branch id, from v5.
    pub branch_id: Option<u32>,
    /// The lock time field; `None` in a v7 transaction without transparent
    /// inputs, which has none.
    pub lock_time: Option<u32>,
    /// The expiry height, from v3.
    pub expiry_height: Option<u32>,
    /// Legacy transparent inputs, a pre-v7 coinbase input included.
    pub inputs: Vec<RawInput<'a>>,
    /// Legacy transparent outputs.
    pub outputs: Vec<RawOutput<'a>>,
    /// PQ inputs (v7).
    pub pq_inputs: Vec<RawInput<'a>>,
    /// PQ outputs (v7).
    pub pq_outputs: Vec<RawPqOutput>,
    /// JoinSplits (v2–v4).
    pub sprout: RawSprout<'a>,
    /// Sapling data (from v4).
    pub sapling: RawSapling<'a>,
    /// The Orchard bundle (from v5).
    pub orchard: Option<RawOrchard<'a>>,
    /// The Ironwood bundle (from v6).
    pub ironwood: Option<RawOrchard<'a>>,
    /// v7's maps and coinbase bundle.
    pub v7: Option<RawV7<'a>>,
}

impl<'a> RawTransaction<'a> {
    /// Reads one transaction, which must be all of `bytes`. Structure only.
    pub fn parse(bytes: &'a [u8]) -> Result<Self, DecodeError> {
        let mut r = Reader::new(bytes);
        let raw = read(&mut r)?;
        r.finish()?;
        Ok(raw)
    }

    /// Whether it is a coinbase: in v7 by its coinbase bundle, before v7 by
    /// a single input naming the null outpoint.
    pub fn is_coinbase(&self) -> bool {
        match &self.v7 {
            Some(v7) => v7.coinbase.is_some(),
            None => matches!(self.inputs.as_slice(), [input] if input.is_null_prevout()),
        }
    }
}

/// One transaction at the cursor.
pub(super) fn read<'a>(r: &mut Reader<'a>) -> Result<RawTransaction<'a>, DecodeError> {
    let start = r.pos();
    let header = r.u32()?;
    let number = header & 0x7FFF_FFFF;
    let (version, group) = if header & 0x8000_0000 != 0 {
        let group = r.u32()?;
        let version = match (number, group) {
            (3, V3_GROUP_ID) => TxVersion::V3,
            (4, V4_GROUP_ID) => TxVersion::V4,
            (5, V5_GROUP_ID) => TxVersion::V5,
            (6, V6_GROUP_ID) => TxVersion::V6,
            (7, V7_GROUP_ID) => TxVersion::V7,
            _ => {
                return Err(DecodeError::VersionGroup {
                    version: number,
                    group,
                })
            }
        };
        (version, Some(group))
    } else if number >= 1 {
        let version = TxVersion::Sprout {
            joinsplits: number >= 2,
        };
        (version, None)
    } else {
        return Err(DecodeError::TxVersion(number));
    };
    let mut raw = RawTransaction {
        bytes: &[],
        version,
        header,
        version_group_id: group,
        branch_id: None,
        lock_time: None,
        expiry_height: None,
        inputs: Vec::new(),
        outputs: Vec::new(),
        pq_inputs: Vec::new(),
        pq_outputs: Vec::new(),
        sprout: RawSprout::default(),
        sapling: RawSapling::default(),
        orchard: None,
        ironwood: None,
        v7: None,
    };
    match version {
        TxVersion::Sprout { .. } | TxVersion::V3 | TxVersion::V4 => read_pre_v5(r, &mut raw)?,
        TxVersion::V5 | TxVersion::V6 => read_v5_family(r, &mut raw)?,
        TxVersion::V7 => v7::read(r, &mut raw)?,
    }
    raw.bytes = r.since(start)?;
    Ok(raw)
}

/// v1–v4: transparent, Sapling (v4), JoinSplits (v2–v4).
fn read_pre_v5<'a>(r: &mut Reader<'a>, raw: &mut RawTransaction<'a>) -> Result<(), DecodeError> {
    let version = raw.version;
    raw.inputs = r.list(MIN_INPUT_LEN, read_input)?;
    raw.outputs = r.list(MIN_OUTPUT_LEN, read_output)?;
    raw.lock_time = Some(r.u32()?);
    if !matches!(version, TxVersion::Sprout { .. }) {
        raw.expiry_height = Some(r.u32()?);
    }
    let mut sapling = RawSapling::default();
    let mut spend_auth = Vec::new();
    let mut output_proofs = Vec::new();
    if version == TxVersion::V4 {
        let value_balance = r.i64()?;
        let spends = r.list(SPEND_V4_LEN, read_spend_v4)?;
        let outputs = r.list(OUTPUT_V4_LEN, read_output_v4)?;
        if spends.is_empty() && outputs.is_empty() {
            if value_balance != 0 {
                return Err(DecodeError::UnbalancedEmptySapling);
            }
        } else {
            sapling.value_balance = value_balance;
        }
        for (spend, proof, sig) in spends {
            sapling.spends.push(spend);
            spend_auth.push((proof, sig));
        }
        for (output, proof) in outputs {
            sapling.outputs.push(output);
            output_proofs.push(proof);
        }
    }
    let joinsplit_proof_len = match version {
        TxVersion::Sprout { joinsplits: true } | TxVersion::V3 => Some(BCTV14_PROOF_LEN),
        TxVersion::V4 => Some(GROTH_PROOF_LEN),
        TxVersion::Sprout { joinsplits: false } | TxVersion::V5 | TxVersion::V6 | TxVersion::V7 => {
            None
        }
    };
    if let Some(proof_len) = joinsplit_proof_len {
        let joinsplit_len = JOINSPLIT_FIXED_LEN.saturating_add(proof_len);
        raw.sprout.joinsplits = r.list(joinsplit_len, |r| read_joinsplit(r, proof_len))?;
        if !raw.sprout.joinsplits.is_empty() {
            raw.sprout.pub_key = Some(r.array()?);
            raw.sprout.sig = Some(r.take(SIGNATURE_LEN)?);
        }
    }
    if !sapling.is_empty() {
        sapling.auth = Some(RawSaplingAuth {
            anchor: None,
            spend_proofs: spend_auth.iter().map(|(proof, _)| *proof).collect(),
            spend_sigs: spend_auth.iter().map(|(_, sig)| *sig).collect(),
            output_proofs,
            binding_sig: read_signature(r)?,
        });
    }
    raw.sapling = sapling;
    Ok(())
}

/// v5 and v6 (ZIP 225 / ZIP 229): v6 appends an Ironwood bundle.
fn read_v5_family<'a>(r: &mut Reader<'a>, raw: &mut RawTransaction<'a>) -> Result<(), DecodeError> {
    let branch = r.u32()?;
    let pools = branch_pools(branch).ok_or(DecodeError::BranchId(branch))?;
    if raw.version == TxVersion::V6 && !pools.ironwood {
        return Err(DecodeError::V6BeforeNu6_3(branch));
    }
    raw.branch_id = Some(branch);
    raw.lock_time = Some(r.u32()?);
    raw.expiry_height = Some(r.u32()?);
    raw.inputs = r.list(MIN_INPUT_LEN, read_input)?;
    raw.outputs = r.list(MIN_OUTPUT_LEN, read_output)?;
    let mut sapling = RawSapling {
        spends: r.list(SPEND_V5_LEN, read_spend_v5)?,
        outputs: r.list(OUTPUT_V5_LEN, read_output_v5)?,
        ..RawSapling::default()
    };
    if !sapling.is_empty() {
        sapling.value_balance = r.i64()?;
        let anchor = match sapling.spends.is_empty() {
            true => None,
            false => Some(r.array()?),
        };
        sapling.auth = Some(RawSaplingAuth {
            anchor,
            spend_proofs: read_each(r, sapling.spends.len(), |r| r.take(GROTH_PROOF_LEN))?,
            spend_sigs: read_each(r, sapling.spends.len(), read_signature)?,
            output_proofs: read_each(r, sapling.outputs.len(), |r| r.take(GROTH_PROOF_LEN))?,
            binding_sig: read_signature(r)?,
        });
    }
    raw.sapling = sapling;
    raw.orchard = read_orchard_bundle(r, ShieldedPool::Orchard)?;
    if raw.orchard.is_some() && !pools.orchard {
        return Err(DecodeError::PoolInactive {
            pool: ShieldedPool::Orchard,
            branch,
        });
    }
    // v6 implies NU6.3, so Ironwood is active.
    if raw.version == TxVersion::V6 {
        raw.ironwood = read_orchard_bundle(r, ShieldedPool::Ironwood)?;
    }
    Ok(())
}

/// `count` items; the caller has bounded `count` by the bytes left.
pub(super) fn read_each<'a, T>(
    r: &mut Reader<'a>,
    count: usize,
    mut read: impl FnMut(&mut Reader<'a>) -> Result<T, DecodeError>,
) -> Result<Vec<T>, DecodeError> {
    let mut items = Vec::with_capacity(count);
    for _ in 0..count {
        items.push(read(r)?);
    }
    Ok(items)
}

/// A pre-v7 signature: 64 bytes.
fn read_signature<'a>(r: &mut Reader<'a>) -> Result<RawSignature<'a>, DecodeError> {
    Ok(RawSignature {
        sighash_info: None,
        signature: r.take(SIGNATURE_LEN)?,
    })
}

fn read_input<'a>(r: &mut Reader<'a>) -> Result<RawInput<'a>, DecodeError> {
    let prev_txid = r.array()?;
    let prev_index = r.u32()?;
    let script = r.var_bytes()?;
    Ok(RawInput {
        prev_txid,
        prev_index,
        sequence: r.u32()?,
        script: Some(script),
        sighash_info: None,
    })
}

pub(super) fn read_output<'a>(r: &mut Reader<'a>) -> Result<RawOutput<'a>, DecodeError> {
    Ok(RawOutput {
        value: r.u64()?,
        script: r.var_bytes()?,
    })
}

fn read_joinsplit<'a>(
    r: &mut Reader<'a>,
    proof_len: usize,
) -> Result<RawJoinSplit<'a>, DecodeError> {
    Ok(RawJoinSplit {
        vpub_old: u64::from(Zatoshis::new(r.u64()?)?),
        vpub_new: u64::from(Zatoshis::new(r.u64()?)?),
        anchor: r.array()?,
        nullifiers: [r.array()?, r.array()?],
        commitments: [r.array()?, r.array()?],
        ephemeral_key: r.array()?,
        random_seed: r.array()?,
        macs: [r.array()?, r.array()?],
        proof: r.take(proof_len)?,
        ciphertexts: [
            r.take(JOINSPLIT_CIPHERTEXT_LEN)?,
            r.take(JOINSPLIT_CIPHERTEXT_LEN)?,
        ],
    })
}

type SpendV4<'a> = (RawSpend<'a>, &'a [u8], RawSignature<'a>);

fn read_spend_v4<'a>(r: &mut Reader<'a>) -> Result<SpendV4<'a>, DecodeError> {
    let spend = RawSpend {
        cv: r.take(32)?,
        anchor: Some(r.array()?),
        nullifier: r.array()?,
        rk: r.take(32)?,
    };
    Ok((spend, r.take(GROTH_PROOF_LEN)?, read_signature(r)?))
}

pub(super) fn read_spend_v5<'a>(r: &mut Reader<'a>) -> Result<RawSpend<'a>, DecodeError> {
    Ok(RawSpend {
        cv: r.take(32)?,
        anchor: None,
        nullifier: r.array()?,
        rk: r.take(32)?,
    })
}

fn read_output_v4<'a>(r: &mut Reader<'a>) -> Result<(RawSaplingOutput<'a>, &'a [u8]), DecodeError> {
    Ok((read_output_v5(r)?, r.take(GROTH_PROOF_LEN)?))
}

pub(super) fn read_output_v5<'a>(r: &mut Reader<'a>) -> Result<RawSaplingOutput<'a>, DecodeError> {
    Ok(RawSaplingOutput {
        cv: r.take(32)?,
        note: read_note(r)?,
    })
}

fn read_note<'a>(r: &mut Reader<'a>) -> Result<RawNote<'a>, DecodeError> {
    Ok(RawNote {
        cm: r.array()?,
        epk: r.array()?,
        enc_compact: r.array()?,
        enc_memo: r.take(512)?,
        enc_tail: r.take(16)?,
        out: r.take(80)?,
    })
}

pub(super) fn read_action<'a>(r: &mut Reader<'a>) -> Result<RawAction<'a>, DecodeError> {
    Ok(RawAction {
        cv: r.take(32)?,
        nullifier: r.array()?,
        rk: r.take(32)?,
        note: read_note(r)?,
    })
}

/// What a consensus branch admits.
pub(super) struct BranchPools {
    pub(super) orchard: bool,
    pub(super) ironwood: bool,
    /// v7 transactions, from NU8.
    pub(super) v7: bool,
}

/// `None` for a branch id this build does not know; Orchard from NU5,
/// Ironwood from NU6.3, v7 from NU8.
pub(super) fn branch_pools(branch: u32) -> Option<BranchPools> {
    use zaino_consensus::branch_id::{
        BLOSSOM, CANOPY, HEARTWOOD, NU5, NU6, NU6_1, NU6_2, NU6_3, NU7, NU8, OVERWINTER, SAPLING,
    };
    let (orchard, ironwood, v7) = match branch {
        SPROUT_BRANCH_ID | OVERWINTER | SAPLING | BLOSSOM | HEARTWOOD | CANOPY => {
            (false, false, false)
        }
        NU5 | NU6 | NU6_1 | NU6_2 => (true, false, false),
        NU6_3 | NU7 => (true, true, false),
        NU8 => (true, true, true),
        _ => return None,
    };
    Some(BranchPools {
        orchard,
        ironwood,
        v7,
    })
}

/// The flag bits `pool` admits before v7; v7 admits all three in both pools
/// at parse (ZIP 248).
pub(super) fn check_flags(pool: ShieldedPool, flags: u8, v7: bool) -> Result<(), DecodeError> {
    let allowed = match (pool, v7) {
        (ShieldedPool::Ironwood, _) | (_, true) => FLAGS_SPENDS_OUTPUTS | FLAG_CROSS_ADDRESS,
        (ShieldedPool::Sapling | ShieldedPool::Orchard, false) => FLAGS_SPENDS_OUTPUTS,
    };
    match flags & !allowed {
        0 => Ok(()),
        _ => Err(DecodeError::Flags { pool, flags }),
    }
}

/// A v5/v6 Orchard or Ironwood bundle; `None` when it has no actions.
fn read_orchard_bundle<'a>(
    r: &mut Reader<'a>,
    pool: ShieldedPool,
) -> Result<Option<RawOrchard<'a>>, DecodeError> {
    let actions = r.list(ACTION_LEN, read_action)?;
    if actions.is_empty() {
        return Ok(None);
    }
    let flags = r.u8()?;
    check_flags(pool, flags, false)?;
    let value_balance = r.i64()?;
    let anchor = r.array()?;
    let proofs = r.var_bytes()?;
    let spend_sigs = read_each(r, actions.len(), read_signature)?;
    Ok(Some(RawOrchard {
        actions,
        flags,
        value_balance,
        auth: Some(RawOrchardAuth {
            anchor,
            proofs,
            spend_sigs,
            binding_sig: read_signature(r)?,
        }),
    }))
}
