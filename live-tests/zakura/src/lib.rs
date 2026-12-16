//! A v7 transaction signer for the NU8 live tests on Zakura and zebrad
//! (ZIP 248, ZIP 273).
//!
//! It funds a PQ coin from an `OP_TRUE` P2SH output, which needs no
//! signature, and spends a PQ coin with a single-key Bonsai script signed by
//! the published `zpq-blake2-160` crate. Transactions are encoded with
//! `zaino-encoding`'s v7 encoder.
//!
//! As ZIP 273, Zakura 1.10.0 and zebrad 8.0.0 have it: the commitment hash is BLAKE2b-256 personalized `ZcashIP273Script`,
//! the signature is over the input's digest under the fixed context
//! `ZcashT`, and no hash-type byte follows it.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use anyhow::{ensure, Context, Result};
use zaino_encoding::raw::{RawDelta, RawInput, RawOutput, RawPqOutput, RawTransaction};
use zaino_encoding::{bundle_type, PQ_FORMAT, PQ_SCHEME};
use zaino_primitives::types::{Network, PqKey, PqLookupAddress};
use zaino_testutils::zakurad::{OP_TRUE_REDEEM, OP_TRUE_SCRIPT};
use zpq_blake2_160::{KeyMode, SigningKey, SIGNATURE_BYTES};

pub use bech32::{Bech32, Bech32m};

/// The `sighashInfo` of sighash variant 0, the only one defined.
const SIGHASH_INFO: [u8; 1] = [0];
/// `OP_CHECKPQSIG`.
const OP_CHECKPQSIG: u8 = 0xba;
/// The commitment hash's personalization (ZIP 273 head and Zakura main).
const COMMITMENT_PERSONAL: &[u8; 16] = b"ZcashIP273Script";
/// The context every PQ transparent signature is made under (ZIP 273).
const SIGNING_CONTEXT: &[u8] = b"ZcashT";
/// ZIP 317's marginal fee.
const MARGINAL_FEE: u64 = 5_000;

fn blake2b(personal: &[u8; 16], parts: &[&[u8]]) -> [u8; 32] {
    let mut state = blake2b_simd::Params::new()
        .hash_length(32)
        .personal(personal)
        .to_state();
    for part in parts {
        state.update(part);
    }
    let mut out = [0; 32];
    out.copy_from_slice(state.finalize().as_bytes());
    out
}

/// `bytes` pushed with the shortest opcode that carries them, as a PQ input
/// script must push.
fn push(bytes: &[u8]) -> Result<Vec<u8>> {
    let mut out = match bytes.len() {
        len @ 2..=0x4b => vec![u8::try_from(len)?],
        len @ 0x4c..=0xff => vec![0x4c, u8::try_from(len)?],
        len => {
            let mut prefix = vec![0x4d];
            prefix.extend(u16::try_from(len)?.to_le_bytes());
            prefix
        }
    };
    out.extend(bytes);
    Ok(out)
}

/// `address` with its data characters changed and the checksum `Ck` made
/// right again.
fn with_groups<Ck: bech32::Checksum>(
    address: &str,
    change: impl FnOnce(&mut Vec<bech32::Fe32>) -> Result<()>,
) -> Result<String> {
    use bech32::Fe32IterExt as _;
    let checked = bech32::primitives::decode::CheckedHrpstring::new::<Ck>(address)
        .map_err(|error| anyhow::anyhow!("{address}: {error}"))?;
    let mut groups = checked
        .data_part_ascii_no_checksum()
        .iter()
        .map(|&group| Ok(bech32::Fe32::from_char(group.into())?))
        .collect::<Result<Vec<_>>>()?;
    change(&mut groups)?;
    let hrp = checked.hrp();
    Ok(groups
        .into_iter()
        .with_checksum::<Ck>(&hrp)
        .chars()
        .collect())
}

/// `address` with a padding bit set, which ZIP 173 and ZIP 316 forbid.
pub fn with_nonzero_padding<Ck: bech32::Checksum>(address: &str) -> Result<String> {
    with_groups::<Ck>(address, |groups| {
        ensure!(groups.len() * 5 % 8 != 0, "{address} has no padding");
        let last = groups.last_mut().context("data")?;
        *last = bech32::Fe32::try_from(last.to_u8() | 1)?;
        Ok(())
    })
}

/// `address` with a whole character of padding more than its bytes need.
pub fn with_excess_padding<Ck: bech32::Checksum>(address: &str) -> Result<String> {
    with_groups::<Ck>(address, |groups| {
        groups.push(bech32::Fe32::Q);
        ensure!(groups.len() * 5 % 8 > 4, "{address}: not excess");
        Ok(())
    })
}

/// A fee at or above ZIP 317's for a transaction of `size` bytes: one
/// action for every 150 bytes, and never under the two grace actions.
pub fn fee_for(size: usize) -> u64 {
    let actions = u64::try_from(size.div_ceil(150)).unwrap_or(u64::MAX);
    MARGINAL_FEE.saturating_mul(actions.max(2))
}

/// A coin to spend: its outpoint and value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Coin {
    /// The creating transaction's id, in wire order.
    pub txid: [u8; 32],
    /// Its index in that transaction's outpoint space.
    pub index: u32,
    /// Its value in zatoshis.
    pub value: u64,
}

/// A built transaction.
#[derive(Clone, Debug)]
pub struct Built {
    /// Its bytes.
    pub bytes: Vec<u8>,
    /// Its id, in wire order.
    pub txid: [u8; 32],
    /// The fee it states.
    pub fee: u64,
}

impl Built {
    fn new(bytes: Vec<u8>, fee: u64) -> Result<Self> {
        let txid = RawTransaction::parse(&bytes)
            .context("the signer's own transaction parses")?
            .txid()?;
        Ok(Self { bytes, txid, fee })
    }

    /// Its id as JSON-RPC displays it.
    pub fn txid_hex(&self) -> String {
        hex::encode(self.txid.iter().rev().copied().collect::<Vec<u8>>())
    }
}

/// A single-key Bonsai signer: one key, the script committing to it, and
/// the lookup address of the coins locked to that script.
pub struct PqSigner {
    key: SigningKey,
}

impl PqSigner {
    /// The regular (wallet) key whose seeds are `seed` repeated.
    pub fn from_seed(seed: u8) -> Self {
        Self {
            key: SigningKey::from_seed(
                KeyMode::Regular,
                &mut [seed; 40],
                [seed.wrapping_add(1); 20],
            ),
        }
    }

    /// The script a spend reveals: `PUSH(public key) OP_CHECKPQSIG`.
    pub fn body(&self) -> Vec<u8> {
        let key = self.key.public_key();
        let mut body = vec![key.len() as u8];
        body.extend(key);
        body.push(OP_CHECKPQSIG);
        body
    }

    /// The commitment a PQ output locked to this key carries.
    pub fn commitment(&self) -> [u8; 32] {
        blake2b(COMMITMENT_PERSONAL, &[&self.body()])
    }

    /// A Revision 0 regtest Unified Address holding the Orchard receiver of
    /// `unified` and this key's PQ receiver, as ZIP 316 encodes one: the
    /// items in typecode order, the padded prefix, F4Jumble, Bech32m.
    pub fn unified_address_beside_orchard(&self, unified: &str) -> Result<String> {
        const PREFIX: &str = "uregtest";
        const ORCHARD: u8 = 0x03;
        const PQ: u8 = 0x04;
        let checked = bech32::primitives::decode::CheckedHrpstring::new::<bech32::Bech32m>(unified)
            .map_err(|error| anyhow::anyhow!("{unified}: {error}"))?;
        ensure!(
            checked.hrp().as_str() == PREFIX,
            "a regtest unified address"
        );
        let jumbled: Vec<u8> = checked.byte_iter().collect();
        let raw = f4jumble::f4jumble_inv(&jumbled).context("F4Jumble")?;
        let mut items = raw
            .len()
            .checked_sub(16)
            .and_then(|end| raw.get(..end))
            .context("no padding")?;
        let orchard = loop {
            let [typecode, len, rest @ ..] = items else {
                anyhow::bail!("{unified} has no Orchard receiver");
            };
            let len = usize::from(*len);
            ensure!(rest.len() >= len, "a receiver past the end");
            let (data, rest) = rest.split_at(len);
            if *typecode == ORCHARD {
                break data;
            }
            items = rest;
        };
        let mut raw = vec![ORCHARD, u8::try_from(orchard.len())?];
        raw.extend(orchard);
        raw.extend([PQ, 33, PQ_SCHEME]);
        raw.extend(self.commitment());
        let mut padding = [0u8; 16];
        padding[..PREFIX.len()].copy_from_slice(PREFIX.as_bytes());
        raw.extend(padding);
        let jumbled = f4jumble::f4jumble(&raw).context("F4Jumble")?;
        Ok(bech32::encode::<bech32::Bech32m>(
            bech32::Hrp::parse(PREFIX)?,
            &jumbled,
        )?)
    }

    /// The regtest lookup address of this key's coins.
    pub fn lookup_address(&self) -> Result<PqLookupAddress> {
        let key = PqKey {
            scheme: PQ_SCHEME,
            commitment: self.commitment(),
        };
        Ok(PqLookupAddress::from_key(key, Network::Regtest)?)
    }

    /// A v7 transaction spending the `OP_TRUE` output `coin` into one PQ
    /// coin of `value` locked to this key, the rest less the fee back to
    /// the `OP_TRUE` script.
    pub fn fund(&self, coin: Coin, value: u64) -> Result<Built> {
        self.fund_removing(coin, value, 0)
    }

    /// [`Self::fund`], which also removes `removed` from circulation
    /// (ZIP 233).
    pub fn fund_removing(&self, coin: Coin, value: u64, removed: u64) -> Result<Built> {
        let build = |fee: u64| -> Result<Vec<u8>> {
            let change = coin
                .value
                .checked_sub(value)
                .and_then(|left| left.checked_sub(removed))
                .and_then(|left| left.checked_sub(fee))
                .context("the coin does not cover the PQ coin and the fee")?;
            let mut unlock = vec![OP_TRUE_REDEEM.len() as u8];
            unlock.extend(OP_TRUE_REDEEM);
            let mut raw = RawTransaction::v7(zaino_consensus::branch_id::NU8, 0);
            raw.inputs = vec![RawInput {
                prev_txid: coin.txid,
                prev_index: coin.index,
                sequence: u32::MAX,
                script: Some(&unlock),
                sighash_info: Some(&SIGHASH_INFO),
            }];
            raw.outputs = vec![RawOutput {
                value: change,
                script: &OP_TRUE_SCRIPT,
            }];
            raw.pq_outputs = vec![RawPqOutput {
                value,
                format: PQ_FORMAT,
                scheme: PQ_SCHEME,
                commitment: self.commitment(),
            }];
            raw.lock_time = Some(0);
            set_deltas(&mut raw, fee, removed)?;
            Ok(raw.encode_v7()?)
        };
        let fee = fee_for(build(0)?.len());
        Built::new(build(fee)?, fee)
    }

    /// A v7 transaction spending the PQ coin `coin`, locked to this key,
    /// to the `OP_TRUE` script, less the fee.
    pub fn spend(&self, coin: Coin) -> Result<Built> {
        let body = self.body();
        let build = |fee: u64, signature: &[u8]| -> Result<Vec<u8>> {
            let paid = coin
                .value
                .checked_sub(fee)
                .context("the PQ coin does not cover the fee")?;
            let mut unlock = push(signature)?;
            unlock.extend(push(&body)?);
            let mut raw = RawTransaction::v7(zaino_consensus::branch_id::NU8, 0);
            raw.pq_inputs = vec![RawInput {
                prev_txid: coin.txid,
                prev_index: coin.index,
                sequence: u32::MAX,
                script: Some(&unlock),
                sighash_info: Some(&SIGHASH_INFO),
            }];
            raw.outputs = vec![RawOutput {
                value: paid,
                script: &OP_TRUE_SCRIPT,
            }];
            raw.lock_time = Some(0);
            set_deltas(&mut raw, fee, 0)?;
            Ok(raw.encode_v7()?)
        };
        // the fee is priced with the signature's final length
        let placeholder = [0u8; SIGNATURE_BYTES];
        let fee = fee_for(build(0, &placeholder)?.len());
        let unsigned = build(fee, &placeholder)?;
        // the id covers no input script, so the placeholder's is the final one
        let txid = RawTransaction::parse(&unsigned)?.txid()?;
        let digest = pq_signature_digest(&txid, coin, self.commitment(), u32::MAX, 0);
        let signature = self
            .key
            .sign(&digest, SIGNING_CONTEXT)
            .map_err(|error| anyhow::anyhow!("the PQ signature: {error:?}"))?;
        let built = Built::new(build(fee, &signature)?, fee)?;
        ensure!(built.txid == txid, "signing changed the transaction id");
        Ok(built)
    }
}

/// States `fee` and what is `removed` from circulation in a transaction
/// with no shielded parts: together, what its transparent side leaves.
fn set_deltas(raw: &mut RawTransaction<'_>, fee: u64, removed: u64) -> Result<()> {
    let (fee, removed) = (i64::try_from(fee)?, i64::try_from(removed)?);
    let left = fee.checked_add(removed).context("in range")?;
    let v7 = raw.v7.as_mut().context("a v7 transaction")?;
    v7.deltas = [
        (bundle_type::TRANSPARENT, left),
        (bundle_type::FEE, -fee),
        (bundle_type::NSM, -removed),
    ]
    .into_iter()
    .filter(|(_, value)| *value != 0)
    .map(|(bundle_type, value)| RawDelta { bundle_type, value })
    .collect();
    Ok(())
}

/// The ZIP 248 variant 0 signature digest of the PQ input at `position`
/// among the PQ inputs of a transaction with no legacy inputs and this one
/// PQ input: the shared prefix (the id, the legacy coins' amounts and
/// scripts, the PQ coins spent), the transparent bundle's id, then the
/// input's own context.
fn pq_signature_digest(
    txid: &[u8; 32],
    coin: Coin,
    commitment: [u8; 32],
    sequence: u32,
    position: u16,
) -> [u8; 32] {
    let mut spent = coin.value.to_le_bytes().to_vec();
    spent.extend([PQ_FORMAT, PQ_SCHEME]);
    spent.extend(commitment);
    let amounts = blake2b(b"ZTxTrAmountsHash", &[]);
    let scripts = blake2b(b"ZTxTrScriptsHash", &[]);
    let pq_spent = blake2b(b"ZTxPqSpentOutHsh", &[&spent]);
    blake2b(
        b"ZcashSigHash_v7_",
        &[
            // the sighash variant
            &[0],
            txid,
            &amounts,
            &scripts,
            &pq_spent,
            // the transparent bundle: type 0, variant 0
            &[0, 0],
            b"ZTxPqSigContext_",
            &coin.txid,
            &coin.index.to_le_bytes(),
            &spent,
            &sequence.to_le_bytes(),
            &position.to_le_bytes(),
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The draft ZIP's worked example: a Bonsai key's single-key script and
    /// the commitment an output paying it carries.
    #[test]
    fn the_commitment_is_the_draft_zips() {
        let key = hex::decode(
            "c7dafd90b356690c2fc2e5f89bbe5174172acde077a719deace0852d8a65eec1bbb72d4c40759d07",
        )
        .expect("hex");
        let mut body = vec![key.len() as u8];
        body.extend(&key);
        body.push(OP_CHECKPQSIG);
        assert_eq!(
            hex::encode(blake2b(COMMITMENT_PERSONAL, &[&body])),
            "40ea1dc25507b3479d9b268a47f3fd5b69abab599f6291780fb799d9ea5f1303"
        );
    }

    /// A signature made here verifies under the published scheme, and both
    /// transactions decode.
    #[test]
    fn a_spend_is_signed_and_decodes() -> Result<()> {
        let signer = PqSigner::from_seed(7);
        let funded = signer.fund(
            Coin {
                txid: [9; 32],
                index: 0,
                value: 100_000_000,
            },
            40_000_000,
        )?;
        let funding = RawTransaction::parse(&funded.bytes)?;
        assert_eq!(funding.pq_outputs[0].commitment, signer.commitment());
        let coin = Coin {
            txid: funded.txid,
            index: 1,
            value: 40_000_000,
        };
        let spent = signer.spend(coin)?;
        let spend = RawTransaction::parse(&spent.bytes)?;
        let script = spend.pq_inputs[0].script.context("a PQ input script")?;
        // PUSHDATA2, the signature, then the pushed body
        let signature = &script[3..3 + SIGNATURE_BYTES];
        let digest = pq_signature_digest(&spent.txid, coin, signer.commitment(), u32::MAX, 0);
        assert!(zpq_blake2_160::verify(
            &signer.key.public_key(),
            &digest,
            SIGNING_CONTEXT,
            signature
        ));
        assert!(spent.fee >= 2 * MARGINAL_FEE);
        Ok(())
    }
}
