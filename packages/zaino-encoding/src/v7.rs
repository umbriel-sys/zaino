//! The v7 transaction format (ZIP 248, with ZIP 273's PQ transparent lists).

use zaino_primitives::types::{ShieldedPool, Zatoshis};

use super::raw::{
    branch_pools, check_flags, read_action, read_each, read_output, read_output_v5, read_spend_v5,
    RawCoinbase, RawDelta, RawInput, RawOrchard, RawOrchardAuth, RawPqOutput, RawSapling,
    RawSaplingAuth, RawSignature, RawTransaction, RawV7, ACTION_LEN, GROTH_PROOF_LEN,
    MIN_OUTPUT_LEN, OUTPUT_V5_LEN, SIGNATURE_LEN, SPEND_V5_LEN,
};
use super::reader::Reader;
use super::DecodeError;

/// The bundle types NU8 defines (ZIP 280), each at variant 0.
pub mod bundle_type {
    /// Transparent inputs and outputs, legacy and PQ.
    pub const TRANSPARENT: u8 = 0;
    /// The coinbase bundle.
    pub const COINBASE: u8 = 1;
    /// Sapling.
    pub const SAPLING: u8 = 2;
    /// Orchard.
    pub const ORCHARD: u8 = 3;
    /// Ironwood.
    pub const IRONWOOD: u8 = 4;
    /// The transaction fee: a value pool delta only.
    pub const FEE: u8 = 5;
    /// The ZIP 233 NSM field: a value pool delta only.
    pub const NSM: u8 = 6;
}
use bundle_type::{COINBASE, IRONWOOD, NSM, ORCHARD, SAPLING, TRANSPARENT};

/// The defined PQ output format and scheme (ZIP 273): Bonsai.
pub const PQ_FORMAT: u8 = 0;
/// See [`PQ_FORMAT`].
pub const PQ_SCHEME: u8 = 1;

/// The longest `coinbaseData`.
pub const MAX_COINBASE_DATA_LEN: usize = 94;
/// Signal codes are bytes in strictly ascending order.
const MAX_MINER_SIGNALS: usize = 256;

/// Type, variant, i64.
const MIN_DELTA_LEN: usize = 10;
/// Type, variant, length.
const MIN_BUNDLE_LEN: usize = 3;
/// Outpoint and sequence.
const V7_INPUT_LEN: usize = 40;
/// Value, format, scheme, commitment.
const PQ_OUTPUT_LEN: usize = 42;
/// `lockboxId` and value.
const MIN_DEPOSIT_LEN: usize = 9;
const MINER_SIGNAL_LEN: usize = 2;
/// `sizeSighashInfo`, the sighash variant and the signature.
const MIN_SIGNATURE_LEN: usize = 66;

/// `sizeProofsOrchard` is `2720 + 2272 * nActionsOrchard`.
const ORCHARD_PROOF_BASE_LEN: usize = 2720;
const ORCHARD_PROOF_ACTION_LEN: usize = 2272;

/// One of a v7 transaction's three maps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BundleMap {
    /// `mValuePoolDeltas`.
    ValuePoolDeltas,
    /// `mEffectBundles`.
    Effects,
    /// `mAuthBundles`.
    Auth,
}

impl core::fmt::Display for BundleMap {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            Self::ValuePoolDeltas => "mValuePoolDeltas",
            Self::Effects => "mEffectBundles",
            Self::Auth => "mAuthBundles",
        })
    }
}

/// The rest of a v7 transaction, after its version group.
pub(super) fn read<'a>(
    r: &mut Reader<'a>,
    raw: &mut RawTransaction<'a>,
) -> Result<(), DecodeError> {
    let branch = r.u32()?;
    let pools = branch_pools(branch).ok_or(DecodeError::BranchId(branch))?;
    if !pools.v7 {
        return Err(DecodeError::V7BeforeNu8(branch));
    }
    raw.branch_id = Some(branch);
    raw.expiry_height = Some(r.u32()?);

    let mut deltas = Vec::new();
    let mut last = None;
    for _ in 0..r.count(MIN_DELTA_LEN)? {
        let bundle_type = read_bundle_id(r, BundleMap::ValuePoolDeltas, &mut last)?;
        let value = r.i64()?;
        if value == 0 {
            return Err(DecodeError::ZeroDelta(bundle_type));
        }
        deltas.push(RawDelta { bundle_type, value });
    }

    let mut v7 = RawV7 {
        deltas,
        coinbase: None,
    };
    let mut has_transparent = false;
    last = None;
    for _ in 0..r.count(MIN_BUNDLE_LEN)? {
        let bundle_type = read_bundle_id(r, BundleMap::Effects, &mut last)?;
        let (declared, start) = bundle_start(r)?;
        match bundle_type {
            TRANSPARENT => {
                read_transparent(r, raw)?;
                has_transparent = true;
            }
            COINBASE => v7.coinbase = Some(read_coinbase(r)?),
            SAPLING => raw.sapling = read_sapling(r)?,
            ORCHARD => raw.orchard = Some(read_orchard(r, ShieldedPool::Orchard)?),
            _ => raw.ironwood = Some(read_orchard(r, ShieldedPool::Ironwood)?),
        }
        check_end(r, bundle_type, declared, start)?;
    }

    last = None;
    for _ in 0..r.count(MIN_BUNDLE_LEN)? {
        let bundle_type = read_bundle_id(r, BundleMap::Auth, &mut last)?;
        let (declared, start) = bundle_start(r)?;
        let without_effect = DecodeError::AuthWithoutEffect(bundle_type);
        match bundle_type {
            TRANSPARENT => {
                if !has_transparent {
                    return Err(without_effect);
                }
                read_transparent_auth(r, raw)?;
            }
            SAPLING => {
                if raw.sapling.is_empty() {
                    return Err(without_effect);
                }
                raw.sapling.auth = Some(read_sapling_auth(r, &raw.sapling)?);
            }
            _ => {
                let bundle = match bundle_type {
                    ORCHARD => raw.orchard.as_mut(),
                    _ => raw.ironwood.as_mut(),
                };
                let bundle = bundle.ok_or(without_effect)?;
                bundle.auth = Some(read_orchard_auth(r, bundle_type, bundle.actions.len())?);
            }
        }
        check_end(r, bundle_type, declared, start)?;
    }

    // the shielded balancing values are the pools' deltas (ZIP 248)
    raw.sapling.value_balance = v7.delta(SAPLING);
    if let Some(bundle) = raw.orchard.as_mut() {
        bundle.value_balance = v7.delta(ORCHARD);
    }
    if let Some(bundle) = raw.ironwood.as_mut() {
        bundle.value_balance = v7.delta(IRONWOOD);
    }
    raw.v7 = Some(v7);
    Ok(())
}

/// A map entry's bundle type, checked against what `map` may hold, the one
/// defined variant, and the strictly ascending order of the map's keys.
fn read_bundle_id(
    r: &mut Reader<'_>,
    map: BundleMap,
    last: &mut Option<u8>,
) -> Result<u8, DecodeError> {
    let read = r.compact_size()?;
    let unknown = DecodeError::BundleType {
        map,
        bundle_type: read,
    };
    let bundle_type = u8::try_from(read).map_err(|_| unknown.clone())?;
    let allowed = match map {
        BundleMap::ValuePoolDeltas => bundle_type <= NSM,
        BundleMap::Effects => bundle_type <= IRONWOOD,
        BundleMap::Auth => bundle_type <= IRONWOOD && bundle_type != COINBASE,
    };
    if !allowed {
        return Err(unknown);
    }
    let variant = r.compact_size()?;
    if variant != 0 {
        return Err(DecodeError::BundleVariant {
            bundle_type,
            variant,
        });
    }
    if last.is_some_and(|last| bundle_type <= last) {
        return Err(DecodeError::BundleOrder { map, bundle_type });
    }
    *last = Some(bundle_type);
    Ok(bundle_type)
}

/// `nBundleDataLen` and where its payload starts.
fn bundle_start(r: &mut Reader<'_>) -> Result<(usize, usize), DecodeError> {
    let declared = r.count(1)?;
    Ok((declared, r.pos()))
}

/// A recognised payload, which started at `start`, is consumed exactly.
fn check_end(
    r: &Reader<'_>,
    bundle_type: u8,
    declared: usize,
    start: usize,
) -> Result<(), DecodeError> {
    let consumed = r.pos().checked_sub(start);
    let consumed = consumed.ok_or(DecodeError::OutOfRange("bundle payload"))?;
    match consumed == declared {
        true => Ok(()),
        false => Err(DecodeError::BundleLength {
            bundle_type,
            declared,
            consumed,
        }),
    }
}

fn read_input<'a>(r: &mut Reader<'a>) -> Result<RawInput<'a>, DecodeError> {
    Ok(RawInput {
        prev_txid: r.array()?,
        prev_index: r.u32()?,
        sequence: r.u32()?,
        script: None,
        sighash_info: None,
    })
}

fn read_pq_output(r: &mut Reader<'_>) -> Result<RawPqOutput, DecodeError> {
    let output = RawPqOutput {
        value: r.u64()?,
        format: r.u8()?,
        scheme: r.u8()?,
        commitment: r.array()?,
    };
    // the format fixes an output's length, so no other can be read past
    match (output.format, output.scheme) {
        (PQ_FORMAT, PQ_SCHEME) => Ok(output),
        (format, scheme) => Err(DecodeError::PqLock { format, scheme }),
    }
}

fn read_transparent<'a>(
    r: &mut Reader<'a>,
    raw: &mut RawTransaction<'a>,
) -> Result<(), DecodeError> {
    raw.inputs = r.list(V7_INPUT_LEN, read_input)?;
    raw.outputs = r.list(MIN_OUTPUT_LEN, read_output)?;
    raw.pq_inputs = r.list(V7_INPUT_LEN, read_input)?;
    raw.pq_outputs = r.list(PQ_OUTPUT_LEN, read_pq_output)?;
    if raw.pq_inputs.iter().any(RawInput::is_null_prevout) {
        return Err(DecodeError::PqNullOutpoint);
    }
    let inputs = !(raw.inputs.is_empty() && raw.pq_inputs.is_empty());
    if !inputs && raw.outputs.is_empty() && raw.pq_outputs.is_empty() {
        return Err(DecodeError::EmptyBundle(TRANSPARENT));
    }
    if inputs {
        raw.lock_time = Some(r.u32()?);
    }
    Ok(())
}

fn read_transparent_auth<'a>(
    r: &mut Reader<'a>,
    raw: &mut RawTransaction<'a>,
) -> Result<(), DecodeError> {
    if raw.inputs.is_empty() && raw.pq_inputs.is_empty() {
        return Err(DecodeError::TransparentAuthWithoutInputs);
    }
    // legacy records, then PQ records, each list in its inputs' order
    for input in raw.inputs.iter_mut().chain(raw.pq_inputs.iter_mut()) {
        input.sighash_info = Some(read_sighash_info(r)?);
        input.script = Some(r.var_bytes()?);
    }
    Ok(())
}

fn read_coinbase<'a>(r: &mut Reader<'a>) -> Result<RawCoinbase<'a>, DecodeError> {
    let block_height = r.u32()?;
    if block_height == 0 {
        return Err(DecodeError::Coinbase("blockHeight is zero"));
    }
    let block_subsidy = r.u64()?;
    let mut lockbox_deposits: Vec<(u32, u64)> = Vec::new();
    let mut deposited = 0u64;
    for _ in 0..r.count(MIN_DEPOSIT_LEN)? {
        // a CompactSize is at most 2^25
        let id = u32::try_from(r.compact_size()?)
            .map_err(|_| DecodeError::Coinbase("lockboxId out of range"))?;
        let value = u64::from(Zatoshis::new(r.u64()?)?);
        if value == 0 {
            return Err(DecodeError::Coinbase("zero lockbox deposit"));
        }
        if lockbox_deposits.last().is_some_and(|(last, _)| id <= *last) {
            return Err(DecodeError::Coinbase("lockboxId not strictly ascending"));
        }
        // a total past u64 is past any subsidy
        deposited = deposited.checked_add(value).ok_or(DecodeError::Coinbase(
            "lockbox deposits exceed blockSubsidy",
        ))?;
        lockbox_deposits.push((id, value));
    }
    if deposited > block_subsidy {
        return Err(DecodeError::Coinbase(
            "lockbox deposits exceed blockSubsidy",
        ));
    }
    let coinbase_data = r.var_bytes()?;
    if coinbase_data.len() > MAX_COINBASE_DATA_LEN {
        return Err(DecodeError::Coinbase("coinbaseData longer than 94 bytes"));
    }
    let miner_signals = r.list(MINER_SIGNAL_LEN, |r| Ok((r.u8()?, r.u8()?)))?;
    let ascending = miner_signals
        .iter()
        .zip(miner_signals.iter().skip(1))
        .all(|((code, _), (next, _))| code < next);
    if !ascending || miner_signals.len() > MAX_MINER_SIGNALS {
        return Err(DecodeError::Coinbase("signalCode not strictly ascending"));
    }
    let poll_digest = match miner_signals.is_empty() {
        true => None,
        false => Some(r.array()?),
    };
    Ok(RawCoinbase {
        block_height,
        block_subsidy,
        lockbox_deposits,
        coinbase_data,
        miner_signals,
        poll_digest,
    })
}

fn read_sapling<'a>(r: &mut Reader<'a>) -> Result<RawSapling<'a>, DecodeError> {
    let sapling = RawSapling {
        spends: r.list(SPEND_V5_LEN, read_spend_v5)?,
        outputs: r.list(OUTPUT_V5_LEN, read_output_v5)?,
        ..RawSapling::default()
    };
    match sapling.is_empty() {
        true => Err(DecodeError::EmptyBundle(SAPLING)),
        false => Ok(sapling),
    }
}

/// `count` items of at least `min_len` bytes, `count` bounded by the bytes
/// left as a wire count is.
fn read_counted<'a, T>(
    r: &mut Reader<'a>,
    count: usize,
    min_len: usize,
    read: impl FnMut(&mut Reader<'a>) -> Result<T, DecodeError>,
) -> Result<Vec<T>, DecodeError> {
    r.fits(count, min_len)?;
    read_each(r, count, read)
}

/// A `sighashInfo` of a transparent, Sapling, Orchard or Ironwood bundle at
/// variant 0 (ZIP 248, bundle-aware parsing rules 2 and 3): it names a
/// sighash variant, and variant 0 carries no associated data. Another
/// variant is read as it stands.
fn read_sighash_info<'a>(r: &mut Reader<'a>) -> Result<&'a [u8], DecodeError> {
    let info = r.var_bytes()?;
    match info {
        [] => Err(DecodeError::EmptySighashInfo),
        [0, associated @ ..] if !associated.is_empty() => {
            Err(DecodeError::SighashAssociatedData(associated.len()))
        }
        _ => Ok(info),
    }
}

fn read_signature<'a>(r: &mut Reader<'a>) -> Result<RawSignature<'a>, DecodeError> {
    Ok(RawSignature {
        sighash_info: Some(read_sighash_info(r)?),
        signature: r.take(SIGNATURE_LEN)?,
    })
}

fn read_sapling_auth<'a>(
    r: &mut Reader<'a>,
    sapling: &RawSapling<'a>,
) -> Result<RawSaplingAuth<'a>, DecodeError> {
    let (spends, outputs) = (sapling.spends.len(), sapling.outputs.len());
    let proof = |r: &mut Reader<'a>| r.take(GROTH_PROOF_LEN);
    Ok(RawSaplingAuth {
        anchor: match spends {
            0 => None,
            _ => Some(r.array()?),
        },
        spend_proofs: read_counted(r, spends, GROTH_PROOF_LEN, proof)?,
        spend_sigs: read_counted(r, spends, MIN_SIGNATURE_LEN, read_signature)?,
        output_proofs: read_counted(r, outputs, GROTH_PROOF_LEN, proof)?,
        binding_sig: read_signature(r)?,
    })
}

fn read_orchard<'a>(r: &mut Reader<'a>, pool: ShieldedPool) -> Result<RawOrchard<'a>, DecodeError> {
    let actions = r.list(ACTION_LEN, read_action)?;
    if actions.is_empty() {
        let bundle_type = match pool {
            ShieldedPool::Ironwood => IRONWOOD,
            ShieldedPool::Sapling | ShieldedPool::Orchard => ORCHARD,
        };
        return Err(DecodeError::EmptyBundle(bundle_type));
    }
    let flags = r.u8()?;
    check_flags(pool, flags, true)?;
    Ok(RawOrchard {
        actions,
        flags,
        value_balance: 0,
        auth: None,
    })
}

fn read_orchard_auth<'a>(
    r: &mut Reader<'a>,
    bundle_type: u8,
    actions: usize,
) -> Result<RawOrchardAuth<'a>, DecodeError> {
    let anchor = r.array()?;
    let proofs = r.var_bytes()?;
    let expected = actions
        .checked_mul(ORCHARD_PROOF_ACTION_LEN)
        .and_then(|len| len.checked_add(ORCHARD_PROOF_BASE_LEN));
    if Some(proofs.len()) != expected {
        return Err(DecodeError::OrchardProofSize {
            bundle_type,
            actions,
            size: proofs.len(),
        });
    }
    Ok(RawOrchardAuth {
        anchor,
        proofs,
        spend_sigs: read_counted(r, actions, MIN_SIGNATURE_LEN, read_signature)?,
        binding_sig: read_signature(r)?,
    })
}
