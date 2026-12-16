//! The v7 encoder: a [`RawTransaction`] back to its bytes.

use super::digest::{has_transparent, has_transparent_auth, DigestError};
use super::raw::{
    RawCoinbase, RawDelta, RawInput, RawOrchard, RawOutput, RawPqOutput, RawSapling, RawSignature,
    RawSprout, RawTransaction, RawV7, TxVersion, V7_GROUP_ID,
};
use super::reader::MAX_COMPACT_SIZE;
use super::v7::bundle_type::{COINBASE, FEE, IRONWOOD, ORCHARD, SAPLING, TRANSPARENT};
use super::DecodeError;

/// The v7 header word: version 7 with `fOverwintered`.
const V7_HEADER: u32 = 0x8000_0007;

/// Why a transaction does not encode.
#[derive(Debug, Clone, thiserror::Error)]
pub enum EncodeError {
    /// Not a v7 transaction: no other version is encoded here.
    #[error("not a v7 transaction")]
    NotV7,
    /// An input or signature of a bundle with authorizing data lacks its
    /// script or `sighashInfo`.
    #[error("{0} lacks authorizing data its bundle carries")]
    MissingAuth(&'static str),
    /// The coinbase amounts do not make a coinbase delta.
    #[error("coinbase amounts out of range")]
    CoinbaseAmounts,
    /// A field every v7 transaction encodes is absent; the lock time is one
    /// where the transaction has an input.
    #[error("no {0}")]
    MissingField(&'static str),
    /// A count or length no CompactSize holds.
    #[error(transparent)]
    Size(#[from] CompactSizeOverflow),
    /// The transaction's digests cannot be computed.
    #[error(transparent)]
    Digest(#[from] DigestError),
    /// The encoding is not one the decoder reads.
    #[error("encodes to an invalid transaction: {0}")]
    Invalid(#[from] DecodeError),
}

/// The consensus amounts of a v7 coinbase transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoinbaseAmounts {
    /// The block subsidy.
    pub block_subsidy: u64,
    /// `(lockboxId, value)` in ascending identifier order, without zero
    /// deposits.
    pub lockbox_deposits: Vec<(u32, u64)>,
    /// The fees the block's other transactions pay.
    pub fees: u64,
    /// The part of `fees` removed from circulation (ZIP 235).
    pub nsm_contribution: u64,
}

impl CoinbaseAmounts {
    /// The coinbase bundle's value pool delta: the subsidy less the lockbox
    /// deposits and the NSM contribution.
    pub fn coinbase_delta(&self) -> Result<i64, EncodeError> {
        let out = self
            .lockbox_deposits
            .iter()
            .try_fold(i128::from(self.nsm_contribution), |total, (_, value)| {
                total.checked_add(i128::from(*value))
            })
            .ok_or(EncodeError::CoinbaseAmounts)?;
        i128::from(self.block_subsidy)
            .checked_sub(out)
            .and_then(|delta| i64::try_from(delta).ok())
            .ok_or(EncodeError::CoinbaseAmounts)
    }

    /// What the transaction's outputs total: the coinbase delta and the fees.
    pub fn payout(&self) -> Result<u64, EncodeError> {
        i128::from(self.coinbase_delta()?)
            .checked_add(i128::from(self.fees))
            .and_then(|payout| u64::try_from(payout).ok())
            .ok_or(EncodeError::CoinbaseAmounts)
    }
}

impl<'a> RawTransaction<'a> {
    /// A v7 transaction with no bundles, to fill in and [`encode`](Self::encode_v7).
    /// `bytes` stays empty: it is set by parsing.
    pub fn v7(branch_id: u32, expiry_height: u32) -> Self {
        Self {
            bytes: &[],
            version: TxVersion::V7,
            header: V7_HEADER,
            version_group_id: Some(V7_GROUP_ID),
            branch_id: Some(branch_id),
            lock_time: None,
            expiry_height: Some(expiry_height),
            inputs: Vec::new(),
            outputs: Vec::new(),
            pq_inputs: Vec::new(),
            pq_outputs: Vec::new(),
            sprout: RawSprout::default(),
            sapling: RawSapling::default(),
            orchard: None,
            ironwood: None,
            v7: Some(RawV7 {
                deltas: Vec::new(),
                coinbase: None,
            }),
        }
    }

    /// A v7 coinbase paying `outputs` and `pq_outputs`, which must total
    /// [`CoinbaseAmounts::payout`] for the transaction to balance. Its
    /// expiry height is `block_height`, as consensus requires.
    pub fn v7_coinbase(
        branch_id: u32,
        block_height: u32,
        amounts: &CoinbaseAmounts,
        coinbase_data: &'a [u8],
        outputs: Vec<RawOutput<'a>>,
        pq_outputs: Vec<RawPqOutput>,
    ) -> Result<Self, EncodeError> {
        let paid = outputs
            .iter()
            .map(|output| output.value)
            .chain(pq_outputs.iter().map(|output| output.value))
            .try_fold(0i64, |total, value| {
                total.checked_add(i64::try_from(value).ok()?)
            })
            .ok_or(EncodeError::CoinbaseAmounts)?;
        let fees = i64::try_from(amounts.fees).map_err(|_| EncodeError::CoinbaseAmounts)?;
        let deltas = [
            (TRANSPARENT, paid.checked_neg()),
            (COINBASE, Some(amounts.coinbase_delta()?)),
            (FEE, Some(fees)),
        ];
        let mut tx = Self::v7(branch_id, block_height);
        tx.outputs = outputs;
        tx.pq_outputs = pq_outputs;
        tx.v7 = Some(RawV7 {
            deltas: deltas
                .into_iter()
                .map(|(bundle_type, value)| {
                    let value = value.ok_or(EncodeError::CoinbaseAmounts)?;
                    Ok(RawDelta { bundle_type, value })
                })
                // a zero delta has no entry
                .filter(|delta| !matches!(delta, Ok(RawDelta { value: 0, .. })))
                .collect::<Result<_, EncodeError>>()?,
            coinbase: Some(RawCoinbase {
                block_height,
                block_subsidy: amounts.block_subsidy,
                lockbox_deposits: amounts.lockbox_deposits.clone(),
                coinbase_data,
                miner_signals: Vec::new(),
                poll_digest: None,
            }),
        });
        Ok(tx)
    }

    /// The v7 encoding. The value pool deltas are `v7.deltas` as given; the
    /// shielded `value_balance` fields are not encoded. Refuses whatever
    /// [`RawTransaction::parse`] would not read back.
    pub fn encode_v7(&self) -> Result<Vec<u8>, EncodeError> {
        let (TxVersion::V7, Some(branch), Some(v7)) = (self.version, self.branch_id, &self.v7)
        else {
            return Err(EncodeError::NotV7);
        };
        let missing = EncodeError::MissingField;
        let mut out = Vec::new();
        out.extend(self.header.to_le_bytes());
        let group = self.version_group_id.ok_or(missing("version group id"))?;
        out.extend(group.to_le_bytes());
        out.extend(branch.to_le_bytes());
        let expiry = self.expiry_height.ok_or(missing("expiry height"))?;
        out.extend(expiry.to_le_bytes());

        compact_size(&mut out, v7.deltas.len())?;
        for delta in &v7.deltas {
            out.extend([delta.bundle_type, 0]);
            out.extend(delta.value.to_le_bytes());
        }

        let mut effects = Vec::new();
        let mut auth = Vec::new();
        if has_transparent(self) {
            let mut payload = Vec::new();
            compact_size(&mut payload, self.inputs.len())?;
            self.inputs
                .iter()
                .for_each(|input| input_effects(&mut payload, input));
            compact_size(&mut payload, self.outputs.len())?;
            for output in &self.outputs {
                payload.extend(output.value.to_le_bytes());
                var_bytes(&mut payload, output.script)?;
            }
            pq_effects(&mut payload, &self.pq_inputs, &self.pq_outputs)?;
            // the field exists exactly when there is an input of either kind
            if !(self.inputs.is_empty() && self.pq_inputs.is_empty()) {
                let lock_time = self.lock_time.ok_or(missing("lock time"))?;
                payload.extend(lock_time.to_le_bytes());
            }
            effects.push((TRANSPARENT, payload));
            if has_transparent_auth(self) {
                let mut payload = Vec::new();
                for input in self.inputs.iter().chain(&self.pq_inputs) {
                    let missing = EncodeError::MissingAuth("a transparent input");
                    var_bytes(&mut payload, input.sighash_info.ok_or(missing.clone())?)?;
                    var_bytes(&mut payload, input.script.ok_or(missing)?)?;
                }
                auth.push((TRANSPARENT, payload));
            }
        }
        if let Some(coinbase) = &v7.coinbase {
            let mut payload = Vec::new();
            coinbase_payload(&mut payload, coinbase)?;
            effects.push((COINBASE, payload));
        }
        if !self.sapling.is_empty() {
            effects.push((SAPLING, sapling_effects(&self.sapling)?));
            if let Some(payload) = sapling_auth(&self.sapling)? {
                auth.push((SAPLING, payload));
            }
        }
        for (bundle_type, bundle) in [(ORCHARD, &self.orchard), (IRONWOOD, &self.ironwood)] {
            let Some(bundle) = bundle else { continue };
            effects.push((bundle_type, orchard_effects(bundle)?));
            if let Some(payload) = orchard_auth(bundle)? {
                auth.push((bundle_type, payload));
            }
        }
        for map in [effects, auth] {
            compact_size(&mut out, map.len())?;
            for (bundle_type, payload) in map {
                out.extend([bundle_type, 0]);
                var_bytes(&mut out, &payload)?;
            }
        }
        RawTransaction::parse(&out)?;
        Ok(out)
    }
}

/// A count or length past the largest CompactSize the protocol admits, which
/// no decoder reads back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a count or length exceeds the largest CompactSize")]
pub struct CompactSizeOverflow;

/// Appends the CompactSize encoding of `n`.
pub(super) fn compact_u32(out: &mut Vec<u8>, n: u32) -> Result<(), CompactSizeOverflow> {
    if u64::from(n) > MAX_COMPACT_SIZE {
        return Err(CompactSizeOverflow);
    }
    match (u8::try_from(n), u16::try_from(n)) {
        (Ok(small), _) if small < 0xfd => out.push(small),
        (_, Ok(short)) => {
            out.push(0xfd);
            out.extend(short.to_le_bytes());
        }
        _ => {
            out.push(0xfe);
            out.extend(n.to_le_bytes());
        }
    }
    Ok(())
}

/// Appends the CompactSize encoding of a count or length.
pub(super) fn compact_size(out: &mut Vec<u8>, n: usize) -> Result<(), CompactSizeOverflow> {
    compact_u32(out, u32::try_from(n).map_err(|_| CompactSizeOverflow)?)
}

/// Appends a CompactSize-prefixed byte string.
pub(super) fn var_bytes(out: &mut Vec<u8>, bytes: &[u8]) -> Result<(), CompactSizeOverflow> {
    compact_size(out, bytes.len())?;
    out.extend(bytes);
    Ok(())
}

/// Appends a v7 input's effecting data: outpoint and sequence.
fn input_effects(out: &mut Vec<u8>, input: &RawInput<'_>) {
    out.extend(input.prev_txid);
    out.extend(input.prev_index.to_le_bytes());
    out.extend(input.sequence.to_le_bytes());
}

/// Appends the PQ lists as the transparent bundle serializes them: both
/// counts always, `00 00` when empty.
pub(super) fn pq_effects(
    out: &mut Vec<u8>,
    inputs: &[RawInput<'_>],
    outputs: &[RawPqOutput],
) -> Result<(), CompactSizeOverflow> {
    compact_size(out, inputs.len())?;
    inputs.iter().for_each(|input| input_effects(out, input));
    compact_size(out, outputs.len())?;
    for output in outputs {
        out.extend(output.value.to_le_bytes());
        out.extend([output.format, output.scheme]);
        out.extend(output.commitment);
    }
    Ok(())
}

/// Appends a coinbase bundle's effecting data.
pub(super) fn coinbase_payload(
    out: &mut Vec<u8>,
    coinbase: &RawCoinbase<'_>,
) -> Result<(), CompactSizeOverflow> {
    out.extend(coinbase.block_height.to_le_bytes());
    out.extend(coinbase.block_subsidy.to_le_bytes());
    compact_size(out, coinbase.lockbox_deposits.len())?;
    for (id, value) in &coinbase.lockbox_deposits {
        compact_u32(out, *id)?;
        out.extend(value.to_le_bytes());
    }
    var_bytes(out, coinbase.coinbase_data)?;
    compact_size(out, coinbase.miner_signals.len())?;
    for (code, level) in &coinbase.miner_signals {
        out.extend([*code, *level]);
    }
    if let Some(digest) = coinbase.poll_digest {
        out.extend(digest);
    }
    Ok(())
}

fn note(out: &mut Vec<u8>, note: &super::raw::RawNote<'_>) {
    out.extend(note.cm);
    out.extend(note.epk);
    out.extend(note.enc_compact);
    out.extend(note.enc_memo);
    out.extend(note.enc_tail);
    out.extend(note.out);
}

fn sapling_effects(sapling: &RawSapling<'_>) -> Result<Vec<u8>, CompactSizeOverflow> {
    let mut out = Vec::new();
    compact_size(&mut out, sapling.spends.len())?;
    for spend in &sapling.spends {
        out.extend(spend.cv);
        out.extend(spend.nullifier);
        out.extend(spend.rk);
    }
    compact_size(&mut out, sapling.outputs.len())?;
    for output in &sapling.outputs {
        out.extend(output.cv);
        note(&mut out, &output.note);
    }
    Ok(out)
}

fn signature(out: &mut Vec<u8>, signature: &RawSignature<'_>) -> Result<(), EncodeError> {
    let info = signature
        .sighash_info
        .ok_or(EncodeError::MissingAuth("a signature"))?;
    var_bytes(out, info)?;
    out.extend(signature.signature);
    Ok(())
}

fn sapling_auth(sapling: &RawSapling<'_>) -> Result<Option<Vec<u8>>, EncodeError> {
    let Some(auth) = &sapling.auth else {
        return Ok(None);
    };
    let mut out = Vec::new();
    if let Some(anchor) = auth.anchor {
        out.extend(anchor);
    }
    auth.spend_proofs
        .iter()
        .for_each(|proof| out.extend(*proof));
    for sig in &auth.spend_sigs {
        signature(&mut out, sig)?;
    }
    auth.output_proofs
        .iter()
        .for_each(|proof| out.extend(*proof));
    signature(&mut out, &auth.binding_sig)?;
    Ok(Some(out))
}

fn orchard_effects(bundle: &RawOrchard<'_>) -> Result<Vec<u8>, CompactSizeOverflow> {
    let mut out = Vec::new();
    compact_size(&mut out, bundle.actions.len())?;
    for action in &bundle.actions {
        out.extend(action.cv);
        out.extend(action.nullifier);
        out.extend(action.rk);
        note(&mut out, &action.note);
    }
    out.push(bundle.flags);
    Ok(out)
}

fn orchard_auth(bundle: &RawOrchard<'_>) -> Result<Option<Vec<u8>>, EncodeError> {
    let Some(auth) = &bundle.auth else {
        return Ok(None);
    };
    let mut out = Vec::new();
    out.extend(auth.anchor);
    var_bytes(&mut out, auth.proofs)?;
    for sig in &auth.spend_sigs {
        signature(&mut out, sig)?;
    }
    signature(&mut out, &auth.binding_sig)?;
    Ok(Some(out))
}
