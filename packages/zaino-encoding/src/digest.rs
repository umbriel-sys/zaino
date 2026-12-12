//! Transaction ids and authorizing-data digests: SHA-256d and the all-`0xFF`
//! placeholder before v5, ZIP 244 for v5, ZIP 229 for v6, ZIP 248 for v7.
//!
//! A digest of a transaction missing a field its version encodes is an
//! error, never a digest of something else.

use blake2b_simd::{Params, State};
use sha2::{Digest as _, Sha256};

use super::encode::{coinbase_payload, compact_size, pq_effects, var_bytes, CompactSizeOverflow};
use super::raw::{
    RawInput, RawOrchard, RawSapling, RawSignature, RawTransaction, RawV7, TxVersion,
};
use super::v7::bundle_type::{COINBASE, IRONWOOD, ORCHARD, SAPLING, TRANSPARENT};

const TX_PREFIX: &[u8; 12] = b"ZcashTxHash_";
const AUTH_PREFIX: &[u8; 12] = b"ZTxAuthHash_";
const PREVOUTS: &[u8; 16] = b"ZTxIdPrevoutHash";
const SEQUENCE: &[u8; 16] = b"ZTxIdSequencHash";
const OUTPUTS: &[u8; 16] = b"ZTxIdOutputsHash";
const SAPLING_SPENDS: &[u8; 16] = b"ZTxIdSSpendsHash";
const SAPLING_SPENDS_COMPACT: &[u8; 16] = b"ZTxIdSSpendCHash";
const SAPLING_SPENDS_NONCOMPACT_V5: &[u8; 16] = b"ZTxIdSSpendNHash";
const SAPLING_SPENDS_NONCOMPACT_V6: &[u8; 16] = b"ZTxIdSSpendNH_v6";
const SAPLING_OUTPUTS: &[u8; 16] = b"ZTxIdSOutputHash";
const SAPLING_OUTPUTS_COMPACT: &[u8; 16] = b"ZTxIdSOutC__Hash";
const SAPLING_OUTPUTS_MEMOS: &[u8; 16] = b"ZTxIdSOutM__Hash";
const SAPLING_OUTPUTS_NONCOMPACT: &[u8; 16] = b"ZTxIdSOutN__Hash";
const AUTH_TRANSPARENT: &[u8; 16] = b"ZTxAuthTransHash";

const V7_HEADERS: &[u8; 16] = b"ZTxIdHeadersH_v7";
const V7_DELTAS: &[u8; 16] = b"ZTxIdVPDeltaHash";
const V7_EFFECTS: &[u8; 16] = b"ZTxIdEffBnd_Hash";
const V7_TRANSPARENT: &[u8; 16] = b"ZTxIdTranspaH_v7";
const V7_PQ_EFFECTS: &[u8; 16] = b"ZTxIdPqTrnspHash";
const V7_COINBASE: &[u8; 16] = b"ZTxIdCoinbasHash";
const V7_AUTH_BUNDLES: &[u8; 16] = b"ZTxAuthBnd__Hash";
const V7_AUTH_TRANSPARENT: &[u8; 16] = b"ZTxAuthTransH_v7";
const V7_AUTH_PQ: &[u8; 16] = b"ZTxAuthPqTrnHash";

/// The authorizing-data commitment of a transaction before v5 (ZIP 244).
const PRE_V5_AUTH_DIGEST: [u8; 32] = [0xff; 32];

/// Why a transaction has no digest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum DigestError {
    /// A field the transaction's version encodes is absent: only a
    /// transaction built by hand can lack one.
    #[error("the transaction has no {0}")]
    MissingField(&'static str),
    /// A count or length no CompactSize holds.
    #[error(transparent)]
    Size(#[from] CompactSizeOverflow),
    /// The hash function answered other than 32 bytes.
    #[error("BLAKE2b answered a digest of the wrong length")]
    HashLength,
}

type Digest = Result<[u8; 32], DigestError>;

/// How one version digests a Sapling bundle's effects.
struct SaplingFormat {
    bundle: &'static [u8; 16],
    spends_noncompact: &'static [u8; 16],
    /// v5 commits to the anchor per spend.
    anchor: bool,
    /// Before v7 the value balance is effecting data.
    value_balance: bool,
}

const SAPLING_V5: SaplingFormat = SaplingFormat {
    bundle: b"ZTxIdSaplingHash",
    spends_noncompact: SAPLING_SPENDS_NONCOMPACT_V5,
    anchor: true,
    value_balance: true,
};

const SAPLING_V6: SaplingFormat = SaplingFormat {
    bundle: b"ZTxIdSaplingHash",
    spends_noncompact: SAPLING_SPENDS_NONCOMPACT_V6,
    anchor: false,
    value_balance: true,
};

const SAPLING_V7: SaplingFormat = SaplingFormat {
    bundle: b"ZTxIdSaplingH_v7",
    spends_noncompact: SAPLING_SPENDS_NONCOMPACT_V6,
    anchor: false,
    value_balance: false,
};

/// How one version digests an Orchard-shaped bundle's effects.
struct BundleFormat {
    bundle: &'static [u8; 16],
    compact: &'static [u8; 16],
    memos: &'static [u8; 16],
    noncompact: &'static [u8; 16],
    /// Before v7 the value balance is effecting data.
    value_balance: bool,
    /// Only the v5 Orchard digest commits to the anchor.
    anchor: bool,
}

const ORCHARD_V5: BundleFormat = BundleFormat {
    bundle: b"ZTxIdOrchardHash",
    compact: b"ZTxIdOrcActCHash",
    memos: b"ZTxIdOrcActMHash",
    noncompact: b"ZTxIdOrcActNHash",
    value_balance: true,
    anchor: true,
};

const ORCHARD_V6: BundleFormat = BundleFormat {
    bundle: b"ZTxIdOrchardH_v6",
    anchor: false,
    ..ORCHARD_V5
};

const ORCHARD_V7: BundleFormat = BundleFormat {
    bundle: b"ZTxIdOrchardH_v7",
    value_balance: false,
    ..ORCHARD_V6
};

const IRONWOOD_V6: BundleFormat = BundleFormat {
    bundle: b"ZTxIdIronwd_H_v6",
    compact: b"ZTxIdIrnActCH_v6",
    memos: b"ZTxIdIrnActMH_v6",
    noncompact: b"ZTxIdIrnActNH_v6",
    value_balance: true,
    anchor: false,
};

const IRONWOOD_V7: BundleFormat = BundleFormat {
    bundle: b"ZTxIdIronwd_Hash",
    value_balance: false,
    ..IRONWOOD_V6
};

/// How one version digests a shielded bundle's authorizing data.
struct AuthFormat {
    personal: &'static [u8; 16],
    anchor: AnchorPlace,
}

/// Where an authorizing digest commits to its bundle's anchor.
#[derive(Clone, Copy, PartialEq, Eq)]
enum AnchorPlace {
    /// v5: the anchor is effecting data.
    Absent,
    /// v6: after the other fields.
    Last,
    /// v7: before them, as serialized.
    First,
}

const SAPLING_AUTH_V5: AuthFormat = AuthFormat {
    personal: b"ZTxAuthSapliHash",
    anchor: AnchorPlace::Absent,
};
const SAPLING_AUTH_V6: AuthFormat = AuthFormat {
    personal: b"ZTxAuthSapliH_v6",
    anchor: AnchorPlace::Last,
};
const SAPLING_AUTH_V7: AuthFormat = AuthFormat {
    personal: b"ZTxAuthSapliH_v7",
    anchor: AnchorPlace::First,
};
const ORCHARD_AUTH_V5: AuthFormat = AuthFormat {
    personal: b"ZTxAuthOrchaHash",
    anchor: AnchorPlace::Absent,
};
const ORCHARD_AUTH_V6: AuthFormat = AuthFormat {
    personal: b"ZTxAuthOrchaH_v6",
    anchor: AnchorPlace::Last,
};
const ORCHARD_AUTH_V7: AuthFormat = AuthFormat {
    personal: b"ZTxAuthOrchaH_v7",
    anchor: AnchorPlace::First,
};
const IRONWOOD_AUTH_V6: AuthFormat = AuthFormat {
    personal: b"ZTxAuthIrnwdH_v6",
    anchor: AnchorPlace::Last,
};
const IRONWOOD_AUTH_V7: AuthFormat = AuthFormat {
    personal: b"ZTxAuthIrnwdHash",
    anchor: AnchorPlace::First,
};

impl RawTransaction<'_> {
    /// The transaction id.
    pub fn txid(&self) -> Result<[u8; 32], DigestError> {
        match (self.version, self.branch_id, &self.v7) {
            (TxVersion::V7, Some(branch), Some(v7)) => v7_txid(self, v7, branch),
            (TxVersion::V7, Some(_), None) => Err(DigestError::MissingField("v7 data")),
            (TxVersion::V5 | TxVersion::V6, Some(branch), _) => zip244_txid(self, branch),
            (TxVersion::V5 | TxVersion::V6 | TxVersion::V7, None, _) => {
                Err(DigestError::MissingField("consensus branch id"))
            }
            (TxVersion::Sprout { .. } | TxVersion::V3 | TxVersion::V4, _, _) => {
                Ok(sha256d(self.bytes))
            }
        }
    }

    /// The authorizing-data commitment: what a block's `hashAuthDataRoot`
    /// tree holds for this transaction.
    pub fn auth_digest(&self) -> Result<[u8; 32], DigestError> {
        let branch = self
            .branch_id
            .ok_or(DigestError::MissingField("consensus branch id"));
        match self.version {
            TxVersion::V7 => v7_auth_digest(self, branch?),
            TxVersion::V5 | TxVersion::V6 => zip244_auth_digest(self, branch?),
            TxVersion::Sprout { .. } | TxVersion::V3 | TxVersion::V4 => Ok(PRE_V5_AUTH_DIGEST),
        }
    }
}

pub(super) fn sha256d(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(Sha256::digest(bytes)).into()
}

fn hasher(personal: &[u8; 16]) -> State {
    Params::new().hash_length(32).personal(personal).to_state()
}

/// A hasher personalized with `prefix` and the branch id.
fn branch_hasher(prefix: &[u8; 12], branch: u32) -> State {
    let mut personal = [0u8; 16];
    for (dst, src) in personal
        .iter_mut()
        .zip(prefix.iter().chain(branch.to_le_bytes().iter()))
    {
        *dst = *src;
    }
    hasher(&personal)
}

fn digest(state: &State) -> Digest {
    <[u8; 32]>::try_from(state.finalize().as_bytes()).map_err(|_| DigestError::HashLength)
}

/// Updates `h` with the CompactSize encoding of `n`.
fn update_compact(h: &mut State, n: usize) -> Result<(), DigestError> {
    let mut bytes = Vec::with_capacity(5);
    compact_size(&mut bytes, n)?;
    h.update(&bytes);
    Ok(())
}

/// Updates `h` with a CompactSize-prefixed byte string.
fn update_var_bytes(h: &mut State, bytes: &[u8]) -> Result<(), DigestError> {
    update_compact(h, bytes.len())?;
    h.update(bytes);
    Ok(())
}

/// A header field, which every transaction of the version has.
fn required(field: Option<u32>, name: &'static str) -> Result<u32, DigestError> {
    field.ok_or(DigestError::MissingField(name))
}

fn zip244_txid(tx: &RawTransaction<'_>, branch: u32) -> Digest {
    let v6 = tx.version == TxVersion::V6;
    let mut header = hasher(b"ZTxIdHeadersHash");
    header
        .update(&tx.header.to_le_bytes())
        .update(&required(tx.version_group_id, "version group id")?.to_le_bytes())
        .update(&branch.to_le_bytes())
        .update(&required(tx.lock_time, "lock time")?.to_le_bytes())
        .update(&required(tx.expiry_height, "expiry height")?.to_le_bytes());
    let mut transparent = hasher(b"ZTxIdTranspaHash");
    if !(tx.inputs.is_empty() && tx.outputs.is_empty()) {
        for part in transparent_parts(tx)? {
            transparent.update(&part);
        }
    }
    let mut h = branch_hasher(TX_PREFIX, branch);
    h.update(&digest(&header)?).update(&digest(&transparent)?);
    if v6 {
        h.update(&sapling_digest(&tx.sapling, &SAPLING_V6)?)
            .update(&bundle_digest(tx.orchard.as_ref(), &ORCHARD_V6)?)
            .update(&bundle_digest(tx.ironwood.as_ref(), &IRONWOOD_V6)?);
    } else {
        h.update(&sapling_digest(&tx.sapling, &SAPLING_V5)?)
            .update(&bundle_digest(tx.orchard.as_ref(), &ORCHARD_V5)?);
    }
    digest(&h)
}

/// The prevouts, sequence and outputs digests of the legacy lists.
fn transparent_parts(tx: &RawTransaction<'_>) -> Result<[[u8; 32]; 3], DigestError> {
    let mut prevouts = hasher(PREVOUTS);
    let mut sequence = hasher(SEQUENCE);
    for input in &tx.inputs {
        prevouts
            .update(&input.prev_txid)
            .update(&input.prev_index.to_le_bytes());
        sequence.update(&input.sequence.to_le_bytes());
    }
    let mut outputs = hasher(OUTPUTS);
    for output in &tx.outputs {
        outputs.update(&output.value.to_le_bytes());
        update_var_bytes(&mut outputs, output.script)?;
    }
    Ok([digest(&prevouts)?, digest(&sequence)?, digest(&outputs)?])
}

/// A Sapling bundle's effects digest; before v7 an empty bundle hashes
/// nothing, and v7 has no entry for one.
fn sapling_digest(sapling: &RawSapling<'_>, format: &SaplingFormat) -> Digest {
    let mut h = hasher(format.bundle);
    if sapling.is_empty() {
        return digest(&h);
    }
    let mut spends = hasher(SAPLING_SPENDS);
    if !sapling.spends.is_empty() {
        let mut compact = hasher(SAPLING_SPENDS_COMPACT);
        let mut noncompact = hasher(format.spends_noncompact);
        // v5 commits to the shared anchor beside each spend
        let anchor = match format.anchor {
            true => Some(
                sapling
                    .auth
                    .as_ref()
                    .and_then(|auth| auth.anchor)
                    .ok_or(DigestError::MissingField("Sapling anchor"))?,
            ),
            false => None,
        };
        for spend in &sapling.spends {
            compact.update(&spend.nullifier);
            noncompact.update(spend.cv);
            if let Some(anchor) = &anchor {
                noncompact.update(anchor);
            }
            noncompact.update(spend.rk);
        }
        spends
            .update(&digest(&compact)?)
            .update(&digest(&noncompact)?);
    }
    let mut outputs = hasher(SAPLING_OUTPUTS);
    if !sapling.outputs.is_empty() {
        let mut compact = hasher(SAPLING_OUTPUTS_COMPACT);
        let mut memos = hasher(SAPLING_OUTPUTS_MEMOS);
        let mut noncompact = hasher(SAPLING_OUTPUTS_NONCOMPACT);
        for output in &sapling.outputs {
            let note = &output.note;
            compact
                .update(&note.cm)
                .update(&note.epk)
                .update(&note.enc_compact);
            memos.update(note.enc_memo);
            noncompact
                .update(output.cv)
                .update(note.enc_tail)
                .update(note.out);
        }
        outputs
            .update(&digest(&compact)?)
            .update(&digest(&memos)?)
            .update(&digest(&noncompact)?);
    }
    h.update(&digest(&spends)?).update(&digest(&outputs)?);
    if format.value_balance {
        h.update(&sapling.value_balance.to_le_bytes());
    }
    digest(&h)
}

/// An Orchard-shaped bundle's effects digest; `None` hashes nothing.
fn bundle_digest(bundle: Option<&RawOrchard<'_>>, format: &BundleFormat) -> Digest {
    let mut h = hasher(format.bundle);
    let Some(bundle) = bundle else {
        return digest(&h);
    };
    let mut compact = hasher(format.compact);
    let mut memos = hasher(format.memos);
    let mut noncompact = hasher(format.noncompact);
    for action in &bundle.actions {
        let note = &action.note;
        compact
            .update(&action.nullifier)
            .update(&note.cm)
            .update(&note.epk)
            .update(&note.enc_compact);
        memos.update(note.enc_memo);
        noncompact
            .update(action.cv)
            .update(action.rk)
            .update(note.enc_tail)
            .update(note.out);
    }
    h.update(&digest(&compact)?)
        .update(&digest(&memos)?)
        .update(&digest(&noncompact)?)
        .update(&[bundle.flags]);
    if format.value_balance {
        h.update(&bundle.value_balance.to_le_bytes());
    }
    if format.anchor {
        let auth = bundle.auth.as_ref();
        let auth = auth.ok_or(DigestError::MissingField("Orchard anchor"))?;
        h.update(&auth.anchor);
    }
    digest(&h)
}

/// Updates `h` with a signature's field encoding.
fn update_signature(h: &mut State, signature: &RawSignature<'_>) -> Result<(), DigestError> {
    if let Some(info) = signature.sighash_info {
        update_var_bytes(h, info)?;
    }
    h.update(signature.signature);
    Ok(())
}

/// A Sapling bundle's authorizing digest; without authorizing data it
/// hashes nothing.
fn sapling_auth_digest(sapling: &RawSapling<'_>, format: &AuthFormat) -> Digest {
    let mut h = hasher(format.personal);
    let Some(auth) = &sapling.auth else {
        return digest(&h);
    };
    // the anchor exists exactly with spends, in every version
    let anchor = |h: &mut State, place| {
        if let Some(anchor) = auth.anchor.filter(|_| format.anchor == place) {
            h.update(&anchor);
        }
    };
    anchor(&mut h, AnchorPlace::First);
    for proof in &auth.spend_proofs {
        h.update(proof);
    }
    for signature in &auth.spend_sigs {
        update_signature(&mut h, signature)?;
    }
    for proof in &auth.output_proofs {
        h.update(proof);
    }
    update_signature(&mut h, &auth.binding_sig)?;
    anchor(&mut h, AnchorPlace::Last);
    digest(&h)
}

/// An Orchard-shaped bundle's authorizing digest; without authorizing data
/// it hashes nothing.
fn bundle_auth_digest(bundle: Option<&RawOrchard<'_>>, format: &AuthFormat) -> Digest {
    let mut h = hasher(format.personal);
    let Some(auth) = bundle.and_then(|bundle| bundle.auth.as_ref()) else {
        return digest(&h);
    };
    if format.anchor == AnchorPlace::First {
        h.update(&auth.anchor);
    }
    h.update(auth.proofs);
    for signature in &auth.spend_sigs {
        update_signature(&mut h, signature)?;
    }
    update_signature(&mut h, &auth.binding_sig)?;
    if format.anchor == AnchorPlace::Last {
        h.update(&auth.anchor);
    }
    digest(&h)
}

fn zip244_auth_digest(tx: &RawTransaction<'_>, branch: u32) -> Digest {
    let mut scripts = hasher(AUTH_TRANSPARENT);
    for input in &tx.inputs {
        let script = input.script;
        let script = script.ok_or(DigestError::MissingField("input script"))?;
        update_var_bytes(&mut scripts, script)?;
    }
    let mut h = branch_hasher(AUTH_PREFIX, branch);
    h.update(&digest(&scripts)?);
    if tx.version == TxVersion::V6 {
        h.update(&sapling_auth_digest(&tx.sapling, &SAPLING_AUTH_V6)?)
            .update(&bundle_auth_digest(tx.orchard.as_ref(), &ORCHARD_AUTH_V6)?)
            .update(&bundle_auth_digest(
                tx.ironwood.as_ref(),
                &IRONWOOD_AUTH_V6,
            )?);
    } else {
        h.update(&sapling_auth_digest(&tx.sapling, &SAPLING_AUTH_V5)?)
            .update(&bundle_auth_digest(tx.orchard.as_ref(), &ORCHARD_AUTH_V5)?);
    }
    digest(&h)
}

/// Updates a bundle-map digest with one entry: type, variant 0, digest.
fn update_entry(h: &mut State, bundle_type: u8, entry: [u8; 32]) {
    h.update(&[bundle_type, 0]).update(&entry);
}

fn v7_txid(tx: &RawTransaction<'_>, v7: &RawV7<'_>, branch: u32) -> Digest {
    let mut header = hasher(V7_HEADERS);
    header
        .update(&tx.header.to_le_bytes())
        .update(&required(tx.version_group_id, "version group id")?.to_le_bytes())
        .update(&branch.to_le_bytes())
        .update(&required(tx.expiry_height, "expiry height")?.to_le_bytes());
    let mut deltas = hasher(V7_DELTAS);
    for delta in &v7.deltas {
        deltas
            .update(&[delta.bundle_type, 0])
            .update(&delta.value.to_le_bytes());
    }
    let mut effects = hasher(V7_EFFECTS);
    if has_transparent(tx) {
        update_entry(&mut effects, TRANSPARENT, v7_transparent_digest(tx)?);
    }
    if let Some(coinbase) = &v7.coinbase {
        let mut h = hasher(V7_COINBASE);
        let mut bytes = Vec::new();
        coinbase_payload(&mut bytes, coinbase)?;
        h.update(&bytes);
        update_entry(&mut effects, COINBASE, digest(&h)?);
    }
    if !tx.sapling.is_empty() {
        let entry = sapling_digest(&tx.sapling, &SAPLING_V7)?;
        update_entry(&mut effects, SAPLING, entry);
    }
    if tx.orchard.is_some() {
        let entry = bundle_digest(tx.orchard.as_ref(), &ORCHARD_V7)?;
        update_entry(&mut effects, ORCHARD, entry);
    }
    if tx.ironwood.is_some() {
        let entry = bundle_digest(tx.ironwood.as_ref(), &IRONWOOD_V7)?;
        update_entry(&mut effects, IRONWOOD, entry);
    }
    let mut h = branch_hasher(TX_PREFIX, branch);
    h.update(&digest(&header)?)
        .update(&digest(&deltas)?)
        .update(&digest(&effects)?);
    digest(&h)
}

/// Whether a v7 transaction has a transparent effecting bundle: one with no
/// input or output of either kind is not encoded.
pub(super) fn has_transparent(tx: &RawTransaction<'_>) -> bool {
    !(tx.inputs.is_empty()
        && tx.outputs.is_empty()
        && tx.pq_inputs.is_empty()
        && tx.pq_outputs.is_empty())
}

/// Whether a v7 transaction has transparent authorizing data.
pub(super) fn has_transparent_auth(tx: &RawTransaction<'_>) -> bool {
    let mut inputs = tx.inputs.iter().chain(&tx.pq_inputs);
    inputs.any(|input| input.script.is_some())
}

fn v7_transparent_digest(tx: &RawTransaction<'_>) -> Digest {
    let mut pq = hasher(V7_PQ_EFFECTS);
    let mut bytes = Vec::new();
    pq_effects(&mut bytes, &tx.pq_inputs, &tx.pq_outputs)?;
    pq.update(&bytes);
    let mut h = hasher(V7_TRANSPARENT);
    for part in transparent_parts(tx)? {
        h.update(&part);
    }
    h.update(&digest(&pq)?);
    // the field exists exactly when there is an input of either kind
    if !(tx.inputs.is_empty() && tx.pq_inputs.is_empty()) {
        h.update(&required(tx.lock_time, "lock time")?.to_le_bytes());
    }
    digest(&h)
}

/// Updates `h` with the authorizing records of `inputs`, as serialized:
/// every input of a transaction with transparent authorizing data has one.
fn update_input_auth(h: &mut State, inputs: &[RawInput<'_>]) -> Result<(), DigestError> {
    let mut bytes = Vec::new();
    for input in inputs {
        let info = input.sighash_info;
        var_bytes(
            &mut bytes,
            info.ok_or(DigestError::MissingField("input sighashInfo"))?,
        )?;
        let script = input.script;
        var_bytes(
            &mut bytes,
            script.ok_or(DigestError::MissingField("input script"))?,
        )?;
    }
    h.update(&bytes);
    Ok(())
}

fn v7_auth_digest(tx: &RawTransaction<'_>, branch: u32) -> Digest {
    let mut bundles = hasher(V7_AUTH_BUNDLES);
    if has_transparent_auth(tx) {
        let mut pq = hasher(V7_AUTH_PQ);
        update_input_auth(&mut pq, &tx.pq_inputs)?;
        let mut h = hasher(V7_AUTH_TRANSPARENT);
        update_input_auth(&mut h, &tx.inputs)?;
        h.update(&digest(&pq)?);
        update_entry(&mut bundles, TRANSPARENT, digest(&h)?);
    }
    if tx.sapling.auth.is_some() {
        let entry = sapling_auth_digest(&tx.sapling, &SAPLING_AUTH_V7)?;
        update_entry(&mut bundles, SAPLING, entry);
    }
    let shielded = [
        (ORCHARD, &tx.orchard, &ORCHARD_AUTH_V7),
        (IRONWOOD, &tx.ironwood, &IRONWOOD_AUTH_V7),
    ];
    for (bundle_type, bundle, format) in shielded {
        if bundle.as_ref().is_some_and(|bundle| bundle.auth.is_some()) {
            let entry = bundle_auth_digest(bundle.as_ref(), format)?;
            update_entry(&mut bundles, bundle_type, entry);
        }
    }
    let mut h = branch_hasher(AUTH_PREFIX, branch);
    h.update(&digest(&bundles)?);
    digest(&h)
}
