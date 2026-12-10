//! The verbose transaction object of `getblock` (verbosity 2 and 3) and
//! `getrawtransaction`, from a transaction's bytes, for every version.
//!
//! Byte fields are held as the validators write them: zebrad 7.3.0 for v1–v6
//! (its builder is this module's test oracle), and Zakura's v7 additions
//! (`pqvin`, `pqvout`, `valuePoolDeltas`, `coinbase`; revision `d38a60ec1`).

use zaino_primitives::types::rpc::{
    CoinbaseVerbose, InputVerbose, JoinSplitVerbose, LockboxDepositVerbose, MinerPollVerbose,
    OrchardActionVerbose, OrchardFlagsVerbose, OrchardVerbose, OutputVerbose, PqInputVerbose,
    PqOutputVerbose, PrevoutVerbose, SaplingOutputVerbose, SaplingSpendVerbose, ScriptPubKey,
    TransactionVerbose, ValuePoolDeltaVerbose,
};
use zaino_primitives::types::{
    BlockConfirmations, BlockHash, Height, MinerSignal, Network, Script, SignedZatoshis,
    TransactionId, TransparentAddress, TransparentCoin, TransparentOutput, Zatoshis,
};

use super::accounting::{self, AccountingError};
use zcash_script::script::Asm as _;

use super::raw::{RawInput, RawNote, RawOrchard, RawSapling, RawSignature, RawTransaction};
use super::v7::{PQ_FORMAT, PQ_SCHEME};
use super::{to_domain, DecodeError};

/// `flagsOrchard` bits.
const FLAG_SPENDS: u8 = 0b01;
const FLAG_OUTPUTS: u8 = 0b10;

/// Where a transaction is, which fixes the block fields of its object.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placement {
    /// In a best-chain block.
    BestChain {
        /// The block's height.
        height: Height,
        /// The block's confirmations.
        confirmations: BlockConfirmations,
        /// The block's hash.
        block_hash: BlockHash,
        /// The block's time.
        time: i64,
    },
    /// In a side-chain block: no height and no confirmations (the
    /// validators write -1 and 0).
    SideChain {
        /// The block's hash.
        block_hash: BlockHash,
        /// The block's time, where the caller has the block (`getblock`);
        /// zebrad's `getrawtransaction` writes none.
        time: Option<i64>,
    },
    /// In the mempool: no block.
    Mempool,
}

/// The output a legacy transparent input spends, as verbosity 3 shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prevout {
    /// The output.
    pub output: TransparentOutput,
    /// The height of the block that created it.
    pub height: Height,
    /// Whether a coinbase transaction created it.
    pub coinbase: bool,
}

/// Why a transaction does not render.
#[derive(Debug, Clone, thiserror::Error)]
pub enum RenderError {
    /// The bytes are not a transaction.
    #[error(transparent)]
    Decode(#[from] DecodeError),
    /// Prevouts do not pair one-to-one with the legacy inputs.
    #[error("{prevouts} prevouts for {inputs} transparent inputs")]
    Prevouts {
        /// Legacy inputs, a coinbase input included.
        inputs: usize,
        /// The entries given.
        prevouts: usize,
    },
    /// A v7 transaction whose bundle carries no authorizing data, which the
    /// object has no way to show.
    #[error("{0} carries no authorizing data")]
    MissingAuth(&'static str),
    /// The fee does not account.
    #[error("fee: {0}")]
    Fee(#[from] AccountingError),
}

/// The transaction object of `bytes` at `placement`.
///
/// `prevouts` is verbosity 3: one entry per legacy input, `None` where the
/// spent output is unknown (and for a coinbase input). Each known entry
/// gives its input a `prevout` object; the fee is rendered only when every
/// spent output is known, and never for a coinbase. `network` encodes
/// addresses and nothing else.
pub fn render_transaction(
    bytes: &[u8],
    placement: Placement,
    prevouts: Option<&[Option<Prevout>]>,
    network: Network,
) -> Result<TransactionVerbose, RenderError> {
    let raw = RawTransaction::parse(bytes)?;
    if let Some(prevouts) = prevouts.filter(|prevouts| prevouts.len() != raw.inputs.len()) {
        return Err(RenderError::Prevouts {
            inputs: raw.inputs.len(),
            prevouts: prevouts.len(),
        });
    }
    let (height, confirmations, block_hash, time) = match placement {
        Placement::BestChain {
            height,
            confirmations,
            block_hash,
            time,
        } => (
            Some(height),
            Some(confirmations),
            Some(block_hash),
            Some(time),
        ),
        Placement::SideChain { block_hash, time } => (None, None, Some(block_hash), time),
        Placement::Mempool => (None, None, None, None),
    };
    let pre_v7_coinbase = raw.v7.is_none() && raw.is_coinbase();
    let inputs = raw
        .inputs
        .iter()
        .enumerate()
        .map(|(index, input)| {
            let script = input
                .script
                .ok_or(RenderError::MissingAuth("a transparent input"))?;
            if raw.v7.is_none() && input.is_null_prevout() {
                return Ok(InputVerbose::Coinbase {
                    coinbase: script.to_vec(),
                    sequence: input.sequence,
                });
            }
            let prevout = prevouts
                .and_then(|prevouts| prevouts.get(index))
                .and_then(Option::as_ref)
                .filter(|_| !pre_v7_coinbase);
            Ok(InputVerbose::Spend {
                txid: TransactionId::from(input.prev_txid),
                vout: input.prev_index,
                script_sig_asm: asm(script, true),
                script_sig: script.to_vec(),
                sequence: input.sequence,
                // zcashd's insight fields, which neither validator writes
                value: None,
                address: None,
                prevout: prevout.map(|prevout| {
                    Box::new(PrevoutVerbose {
                        generated: prevout.coinbase,
                        height: prevout.height,
                        value: prevout.output.value,
                        script_pub_key: script_pub_key(prevout.output.script.as_bytes(), network),
                    })
                }),
            })
        })
        .collect::<Result<Vec<_>, RenderError>>()?;
    let outputs = (0u32..)
        .zip(&raw.outputs)
        .map(|(n, output)| {
            Ok(OutputVerbose {
                value: Zatoshis::new(output.value).map_err(DecodeError::from)?,
                n,
                script_pub_key: script_pub_key(output.script, network),
            })
        })
        .collect::<Result<Vec<_>, RenderError>>()?;
    let overwintered = raw.header & 0x8000_0000 != 0;
    Ok(TransactionVerbose {
        in_active_chain: Some(matches!(placement, Placement::BestChain { .. })),
        hex: bytes.to_vec(),
        height,
        confirmations,
        fee: fee(&raw, prevouts)?,
        inputs,
        outputs,
        sapling_spends: sapling_spends(&raw.sapling)?,
        sapling_outputs: sapling_outputs(&raw.sapling)?,
        joinsplits: joinsplits(&raw)?,
        binding_sig: match &raw.sapling.auth {
            Some(auth) => Some(array(auth.binding_sig.signature)?),
            None => None,
        },
        joinsplit_pub_key: raw.sprout.pub_key.map(reversed),
        joinsplit_sig: raw.sprout.sig.map(array).transpose()?,
        // the validators write an Orchard object for every transaction
        orchard: Some(orchard(raw.orchard.as_ref())?),
        ironwood: raw
            .ironwood
            .as_ref()
            .map(|bundle| orchard(Some(bundle)))
            .transpose()?,
        pq_inputs: raw
            .pq_inputs
            .iter()
            .map(pq_input)
            .collect::<Result<_, _>>()?,
        pq_outputs: pq_outputs(&raw)?,
        value_pool_deltas: raw.v7.as_ref().map(value_pool_deltas).transpose()?,
        coinbase: raw
            .v7
            .as_ref()
            .and_then(|v7| v7.coinbase.as_ref())
            .map(coinbase)
            .transpose()?,
        value_balance: Some(
            SignedZatoshis::try_new(raw.sapling.value_balance).map_err(DecodeError::from)?,
        ),
        size: Some(
            u64::try_from(bytes.len()).map_err(|_| DecodeError::OutOfRange("transaction size"))?,
        ),
        time,
        txid: TransactionId::from(raw.txid().map_err(DecodeError::from)?),
        // before v5 the validators write no `authdigest`
        auth_digest: match raw.branch_id {
            Some(_) => Some(reversed(raw.auth_digest().map_err(DecodeError::from)?)),
            None => None,
        },
        overwintered,
        version: raw.header & 0x7fff_ffff,
        version_group_id: raw.version_group_id.map(|id| id.to_be_bytes().to_vec()),
        lock_time: match (raw.lock_time, &raw.v7) {
            (Some(lock_time), _) => lock_time,
            // ZIP 248: a v7 transaction without transparent inputs has no
            // lock time field, and its lock time is 0
            (None, Some(_)) => 0,
            (None, None) => return Err(DecodeError::OutOfRange("lock time").into()),
        },
        // the validators write `expiryheight` for Overwinter and later
        expiry_height: match (overwintered, raw.expiry_height) {
            (true, Some(height)) => Some(Height::try_from(height).map_err(DecodeError::from)?),
            (true, None) => return Err(DecodeError::OutOfRange("expiry height").into()),
            (false, _) => None,
        },
        block_hash,
        block_time: time,
    })
}

/// The fee, where verbosity 3 shows one: not for a coinbase, and only with
/// every spent output known. A v7 transaction states its own.
fn fee(
    raw: &RawTransaction<'_>,
    prevouts: Option<&[Option<Prevout>]>,
) -> Result<Option<Zatoshis>, RenderError> {
    let Some(prevouts) = prevouts else {
        return Ok(None);
    };
    if raw.is_coinbase() {
        return Ok(None);
    }
    let Some(spent) = prevouts
        .iter()
        .map(|prevout| Some(TransparentCoin::Legacy(prevout.as_ref()?.output.clone())))
        .collect::<Option<Vec<_>>>()
    else {
        return Ok(None);
    };
    Ok(Some(accounting::fee(&to_domain(raw)?, &spent)?))
}

/// zebrad's disassembly of `script`, through `zcash_script` as zebrad's.
fn asm(script: &[u8], attempt_sighash_decode: bool) -> String {
    zcash_script::script::Code(script.to_vec()).to_asm(attempt_sighash_decode)
}

/// zebrad's `scriptPubKey` object for `script`.
pub fn script_pub_key(script: &[u8], network: Network) -> ScriptPubKey {
    use zcash_script::solver::ScriptKind;
    let code = zcash_script::script::Code(script.to_vec());
    let kind = code
        .to_component()
        .ok()
        .and_then(|component| component.refine().ok())
        .and_then(|component| zcash_script::solver::standard(&component));
    let script_type = match kind {
        Some(ScriptKind::PubKeyHash { .. }) => "pubkeyhash",
        Some(ScriptKind::ScriptHash { .. }) => "scripthash",
        Some(ScriptKind::MultiSig { .. }) => "multisig",
        Some(ScriptKind::NullData { .. }) => "nulldata",
        Some(ScriptKind::PubKey { .. }) => "pubkey",
        None => "nonstandard",
    };
    let address = TransparentAddress::from_standard_script(script, network);
    ScriptPubKey {
        script: Script::new(script.to_vec()),
        asm: Some(code.to_asm(false)),
        script_type: Some(script_type.to_owned()),
        // zebrad writes `reqSigs` only beside an address
        required_signatures: address.as_ref().map(|_| 1),
        addresses: address.into_iter().collect(),
    }
}

/// A field in the reversed order the validators display it in.
fn reversed<const N: usize>(mut bytes: [u8; N]) -> [u8; N] {
    bytes.reverse();
    bytes
}

/// A fixed-size field the raw layer holds as a slice of that size.
fn array<const N: usize>(bytes: &[u8]) -> Result<[u8; N], RenderError> {
    bytes.try_into().map_err(|_| {
        RenderError::Decode(DecodeError::Truncated {
            offset: 0,
            needed: N,
        })
    })
}

fn signature(signature: &RawSignature<'_>) -> Vec<u8> {
    signature.signature.to_vec()
}

fn enc_ciphertext(note: &RawNote<'_>) -> Vec<u8> {
    [&note.enc_compact[..], note.enc_memo, note.enc_tail].concat()
}

fn sapling_spends(sapling: &RawSapling<'_>) -> Result<Vec<SaplingSpendVerbose>, RenderError> {
    if sapling.spends.is_empty() {
        return Ok(Vec::new());
    }
    let missing = RenderError::MissingAuth("the Sapling bundle");
    let auth = sapling.auth.as_ref().ok_or(missing.clone())?;
    let proofs = auth.spend_proofs.iter().zip(&auth.spend_sigs);
    sapling
        .spends
        .iter()
        .zip(proofs)
        .map(|(spend, (proof, sig))| {
            // v4 carries an anchor per spend; later versions share one
            let anchor = spend.anchor.or(auth.anchor).ok_or(missing.clone())?;
            Ok(SaplingSpendVerbose {
                cv: reversed(array(spend.cv)?),
                anchor: reversed(anchor),
                nullifier: reversed(spend.nullifier),
                rk: reversed(array(spend.rk)?),
                proof: proof.to_vec(),
                spend_auth_sig: signature(sig),
            })
        })
        .collect()
}

fn sapling_outputs(sapling: &RawSapling<'_>) -> Result<Vec<SaplingOutputVerbose>, RenderError> {
    if sapling.outputs.is_empty() {
        return Ok(Vec::new());
    }
    let auth = sapling
        .auth
        .as_ref()
        .ok_or(RenderError::MissingAuth("the Sapling bundle"))?;
    sapling
        .outputs
        .iter()
        .zip(&auth.output_proofs)
        .map(|(output, proof)| {
            Ok(SaplingOutputVerbose {
                cv: reversed(array(output.cv)?),
                cmu: reversed(output.note.cm),
                ephemeral_key: reversed(output.note.epk),
                enc_ciphertext: enc_ciphertext(&output.note),
                out_ciphertext: output.note.out.to_vec(),
                proof: proof.to_vec(),
            })
        })
        .collect()
}

fn joinsplits(raw: &RawTransaction<'_>) -> Result<Vec<JoinSplitVerbose>, RenderError> {
    raw.sprout
        .joinsplits
        .iter()
        .map(|joinsplit| {
            Ok(JoinSplitVerbose {
                vpub_old: Zatoshis::new(joinsplit.vpub_old).map_err(DecodeError::from)?,
                vpub_new: Zatoshis::new(joinsplit.vpub_new).map_err(DecodeError::from)?,
                anchor: reversed(joinsplit.anchor),
                nullifiers: joinsplit.nullifiers.map(reversed).to_vec(),
                commitments: joinsplit.commitments.map(reversed).to_vec(),
                one_time_pub_key: reversed(joinsplit.ephemeral_key),
                random_seed: reversed(joinsplit.random_seed),
                macs: joinsplit.macs.map(reversed).to_vec(),
                proof: joinsplit.proof.to_vec(),
                ciphertexts: joinsplit.ciphertexts.map(<[u8]>::to_vec).to_vec(),
            })
        })
        .collect()
}

/// The Orchard-shaped object: of an absent bundle, no actions, a zero
/// balance and nothing else.
fn orchard(bundle: Option<&RawOrchard<'_>>) -> Result<OrchardVerbose, RenderError> {
    let Some(bundle) = bundle else {
        return Ok(OrchardVerbose {
            actions: Vec::new(),
            value_balance: SignedZatoshis::default(),
            flags: None,
            anchor: None,
            proof: None,
            binding_sig: None,
        });
    };
    let auth = bundle
        .auth
        .as_ref()
        .ok_or(RenderError::MissingAuth("an Orchard or Ironwood bundle"))?;
    let actions = bundle
        .actions
        .iter()
        .zip(&auth.spend_sigs)
        .map(|(action, sig)| {
            Ok(OrchardActionVerbose {
                cv: array(action.cv)?,
                nullifier: action.nullifier,
                rk: array(action.rk)?,
                cmx: action.note.cm,
                ephemeral_key: action.note.epk,
                enc_ciphertext: enc_ciphertext(&action.note),
                spend_auth_sig: signature(sig),
                out_ciphertext: action.note.out.to_vec(),
            })
        })
        .collect::<Result<_, RenderError>>()?;
    Ok(OrchardVerbose {
        actions,
        value_balance: SignedZatoshis::try_new(bundle.value_balance).map_err(DecodeError::from)?,
        flags: Some(OrchardFlagsVerbose {
            enable_outputs: bundle.flags & FLAG_OUTPUTS != 0,
            enable_spends: bundle.flags & FLAG_SPENDS != 0,
        }),
        anchor: Some(reversed(auth.anchor)),
        proof: Some(auth.proofs.to_vec()),
        binding_sig: Some(array(auth.binding_sig.signature)?),
    })
}

fn pq_input(input: &RawInput<'_>) -> Result<PqInputVerbose, RenderError> {
    let script = input.script.ok_or(RenderError::MissingAuth("a PQ input"))?;
    Ok(PqInputVerbose {
        txid: TransactionId::from(input.prev_txid),
        vout: input.prev_index,
        script_sig: script.to_vec(),
        sequence: input.sequence,
        prevout: None,
    })
}

/// The validators' name for the one defined PQ parameter set; the decoder
/// admits no other format and scheme.
fn parameter_set(format: u8, scheme: u8) -> Result<&'static str, RenderError> {
    match (format, scheme) {
        (PQ_FORMAT, PQ_SCHEME) => Ok("bonsai"),
        _ => Err(DecodeError::PqLock { format, scheme }.into()),
    }
}

/// PQ outputs, numbered after the legacy outputs.
fn pq_outputs(raw: &RawTransaction<'_>) -> Result<Vec<PqOutputVerbose>, RenderError> {
    let first =
        u32::try_from(raw.outputs.len()).map_err(|_| DecodeError::OutOfRange("output count"))?;
    (first..)
        .zip(&raw.pq_outputs)
        .map(|(n, output)| {
            Ok(PqOutputVerbose {
                value: Zatoshis::new(output.value).map_err(DecodeError::from)?,
                n,
                parameter_set: parameter_set(output.format, output.scheme)?.to_owned(),
                format: output.format,
                scheme: output.scheme,
                commitment: output.commitment,
            })
        })
        .collect()
}

fn value_pool_deltas(
    v7: &super::raw::RawV7<'_>,
) -> Result<Vec<ValuePoolDeltaVerbose>, RenderError> {
    v7.deltas
        .iter()
        .map(|delta| {
            Ok(ValuePoolDeltaVerbose {
                bundle_type: u32::from(delta.bundle_type),
                bundle_variant: 0,
                value: SignedZatoshis::try_new(delta.value).map_err(DecodeError::from)?,
            })
        })
        .collect()
}

fn coinbase(coinbase: &super::raw::RawCoinbase<'_>) -> Result<CoinbaseVerbose, RenderError> {
    Ok(CoinbaseVerbose {
        block_height: coinbase.block_height,
        block_subsidy: Zatoshis::new(coinbase.block_subsidy).map_err(DecodeError::from)?,
        lockbox_deposits: coinbase
            .lockbox_deposits
            .iter()
            .map(|(lockbox_id, value)| {
                Ok(LockboxDepositVerbose {
                    lockbox_id: *lockbox_id,
                    value: Zatoshis::new(*value).map_err(DecodeError::from)?,
                })
            })
            .collect::<Result<_, RenderError>>()?,
        coinbase_data: coinbase.coinbase_data.to_vec(),
        miner_poll: coinbase.poll_digest.map(|poll_digest| MinerPollVerbose {
            poll_digest,
            signals: coinbase
                .miner_signals
                .iter()
                .map(|(signal_code, level_of_support)| MinerSignal {
                    signal_code: *signal_code,
                    level_of_support: *level_of_support,
                })
                .collect(),
        }),
    })
}
