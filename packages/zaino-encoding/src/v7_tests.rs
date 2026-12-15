//! v7 tests against the upstream vectors, held as data in `test_vectors/`
//! under their licences (`LICENSE-MIT`, `LICENSE-APACHE`,
//! `zip_0248_pq.COPYRIGHT`).
//!
//! Used, from `zcash/zcash-test-vectors` at master `6a87933`:
//! - `zip_0248_tx.json`: 20 whole transactions, each with its txid and
//!   authorizing-data digest.
//! - `zip_0248_invalid.json`: 47 transactions, each breaking one rule at a
//!   named stage (`parse`, `bundle_parse`, `consensus`).
//! - `zip_0248_pq.json`: 5 whole transactions with PQ inputs and outputs.
//! - `zip_0248_parser.json`: 5 transactions holding a bundle NU8 does not
//!   register.
//!
//! Held back:
//! - `zip_0248_zakura.json` (master): provisional version group and branch
//!   ids and the transparent bundle before the PQ lists, so no transaction
//!   in it is a v7 transaction as specified.
//! - `zip_0248.json` (master, 170 digest nodes): each row is a BLAKE2b
//!   preimage and its digest, not a transaction, so it exercises a hash
//!   function and no decoder.
//! - Each vector's signature digests: this crate signs nothing.

use serde_json::Value;
use zaino_consensus::branch_id::{NU7, NU8};
use zaino_primitives::types::Height;

use super::raw::{RawOutput, RawPqOutput, RawTransaction, TxVersion, V7_GROUP_ID};
use super::*;

const TX_VECTORS: &str = include_str!("test_vectors/zip_0248_tx.json");
const INVALID_VECTORS: &str = include_str!("test_vectors/zip_0248_invalid.json");
const PQ_VECTORS: &str = include_str!("test_vectors/zip_0248_pq.json");
const PARSER_VECTORS: &str = include_str!("test_vectors/zip_0248_parser.json");

/// A vector file's rows, after its source and column-name rows.
fn rows(file: &str) -> Vec<Value> {
    let rows: Vec<Value> = serde_json::from_str(file).expect("valid JSON");
    rows.into_iter().skip(2).collect()
}

fn text(row: &Value, column: usize) -> &str {
    row[column].as_str().expect("a string column")
}

fn bytes(row: &Value, column: usize) -> Vec<u8> {
    hex::decode(text(row, column)).expect("hex")
}

/// `(name, tx, txid, auth_digest)` of every whole-transaction vector.
fn valid() -> Vec<(String, Vec<u8>, String, String)> {
    let of = |file, name: usize, tx: usize| {
        rows(file).into_iter().map(move |row| {
            (
                text(&row, name).to_owned(),
                bytes(&row, tx),
                text(&row, tx + 1).to_owned(),
                text(&row, tx + 2).to_owned(),
            )
        })
    };
    // zip_0248_tx: scenario, bundle_types, tx, txid, auth_digest, …
    // zip_0248_pq: name, tx, txid, auth_digest, …
    of(TX_VECTORS, 0, 2).chain(of(PQ_VECTORS, 0, 1)).collect()
}

/// Every whole transaction: its pinned txid and authorizing digest, the
/// encoder writing it back byte for byte, and its domain form.
#[test]
fn every_valid_vector_gives_its_pinned_digests() {
    let vectors = valid();
    assert_eq!(vectors.len(), 25);
    for (name, tx, txid, auth_digest) in &vectors {
        let raw = RawTransaction::parse(tx).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(raw.version, TxVersion::V7, "{name}");
        let digests = (raw.txid(), raw.auth_digest());
        assert_eq!(
            digests.0.map(hex::encode).as_ref(),
            Ok(txid),
            "{name}: txid"
        );
        assert_eq!(
            digests.1.map(hex::encode).as_ref(),
            Ok(auth_digest),
            "{name}: auth"
        );
        assert_eq!(
            raw.encode_v7().unwrap_or_else(|e| panic!("{name}: {e}")),
            *tx,
            "{name}: encoding"
        );
        let domain = parse_transaction(tx).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(hex::encode(<[u8; 32]>::from(domain.txid)), *txid, "{name}");
        let v7 = domain.v7.as_ref().expect("v7 data");
        assert_eq!(v7.coinbase.is_some(), raw.is_coinbase(), "{name}");
        assert_eq!(
            domain.transparent.pq_outputs.len(),
            raw.pq_outputs.len(),
            "{name}"
        );
    }
}

/// zebra reads every whole transaction as this crate does: its conversion
/// is our domain transaction, and its txid and authorizing digest are ours.
#[test]
fn zebra_reads_every_valid_vector_the_same() {
    use zebra_chain::serialization::ZcashDeserializeInto as _;
    for (name, tx, _, _) in &valid() {
        let zebra: zebra_chain::transaction::Transaction = tx
            .zcash_deserialize_into()
            .unwrap_or_else(|e| panic!("{name}: zebra: {e}"));
        let converted = zaino_primitives::zebra::transaction_from_zebra(&zebra)
            .unwrap_or_else(|e| panic!("{name}: conversion: {e}"));
        let domain = parse_transaction(tx).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(converted, domain, "{name}");
        let raw = RawTransaction::parse(tx).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(
            zebra.auth_digest().map(|digest| digest.0),
            raw.auth_digest().ok(),
            "{name}: auth"
        );
    }
}

/// The vectors reach every bundle type, both PQ lists, lockbox deposits and
/// miner signals.
#[test]
fn the_valid_vectors_cover_the_format() {
    let vectors = valid();
    let parsed: Vec<_> = vectors
        .iter()
        .map(|(_, tx, _, _)| RawTransaction::parse(tx).expect("valid"))
        .collect();
    let any = |holds: &dyn Fn(&RawTransaction<'_>) -> bool| parsed.iter().any(holds);
    let coinbase = |holds: &dyn Fn(&raw::RawCoinbase<'_>) -> bool| {
        any(&|tx| {
            tx.v7
                .as_ref()
                .and_then(|v7| v7.coinbase.as_ref())
                .is_some_and(holds)
        })
    };
    assert!(any(&|tx| !tx.inputs.is_empty()));
    assert!(any(&|tx| !tx.pq_inputs.is_empty()));
    assert!(any(&|tx| !tx.pq_outputs.is_empty()));
    assert!(any(&|tx| !tx.sapling.spends.is_empty()));
    assert!(any(&|tx| tx.orchard.is_some()));
    assert!(any(&|tx| tx.ironwood.is_some()));
    assert!(any(&|tx| tx
        .v7
        .as_ref()
        .is_some_and(|v7| v7.delta(bundle_type::NSM) != 0)));
    assert!(coinbase(&|coinbase| !coinbase.lockbox_deposits.is_empty()));
    assert!(coinbase(&|coinbase| coinbase.poll_digest.is_some()));
}

/// Every `parse` and `bundle_parse` vector is refused; every `consensus`
/// vector, whose rule is a validator's, is read.
#[test]
fn every_invalid_vector_is_refused_at_its_stage() {
    let rows = rows(INVALID_VECTORS);
    let (mut refused, mut read) = (0, 0);
    for row in &rows {
        // name, stage, required_bundle_types, rule, tx
        let (name, stage, rule) = (text(row, 0), text(row, 1), text(row, 3));
        let tx = bytes(row, 4);
        let parsed = RawTransaction::parse(&tx);
        match stage {
            "parse" | "bundle_parse" => {
                assert!(parsed.is_err(), "{name} must be refused: {rule}");
                assert!(parse_transaction(&tx).is_err(), "{name}");
                refused += 1;
            }
            "consensus" => {
                let raw = parsed.unwrap_or_else(|e| panic!("{name} ({rule}): {e}"));
                assert_eq!(raw.encode_v7().expect("encodes"), tx, "{name}");
                read += 1;
            }
            other => panic!("{name}: unknown stage {other}"),
        }
    }
    assert_eq!((refused, read), (33, 14));
}

/// A bundle type or variant NU8 does not register is refused, as ZIP 248's
/// bundle availability rule has a validator refuse it.
#[test]
fn every_unregistered_bundle_is_refused() {
    let rows = rows(PARSER_VECTORS);
    assert_eq!(rows.len(), 5);
    for row in &rows {
        // name, tx, four header fields, three maps, parse_success, nu8_consensus_accepts
        let name = text(row, 0);
        assert_eq!(row[10], false, "{name}: refused by NU8 consensus");
        let error = RawTransaction::parse(&bytes(row, 1)).expect_err(name);
        assert!(
            matches!(
                error,
                DecodeError::BundleType { .. } | DecodeError::BundleVariant { .. }
            ),
            "{name}: {error}"
        );
    }
}

/// Every truncation of every valid vector is refused.
#[test]
fn every_truncation_is_refused() {
    for (name, tx, _, _) in valid() {
        // long shielded payloads: sample the cuts
        let step = (tx.len() / 512).max(1);
        for cut in (0..tx.len()).step_by(step) {
            assert!(
                RawTransaction::parse(&tx[..cut]).is_err(),
                "{name} cut at {cut}"
            );
        }
    }
}

fn compact(out: &mut Vec<u8>, n: usize) {
    assert!(n < 0xfd, "builders write small counts");
    out.push(n as u8);
}

/// A v7 transaction of the given maps: `(type, variant, value)` deltas and
/// `(type, variant, payload)` bundles.
fn v7_tx(
    branch: u32,
    deltas: &[(u8, u8, i64)],
    effects: &[(u8, u8, Vec<u8>)],
    auth: &[(u8, u8, Vec<u8>)],
) -> Vec<u8> {
    let mut tx = 0x8000_0007u32.to_le_bytes().to_vec();
    tx.extend(V7_GROUP_ID.to_le_bytes());
    tx.extend(branch.to_le_bytes());
    tx.extend(0u32.to_le_bytes());
    compact(&mut tx, deltas.len());
    for (bundle_type, variant, value) in deltas {
        tx.extend([*bundle_type, *variant]);
        tx.extend(value.to_le_bytes());
    }
    for map in [effects, auth] {
        compact(&mut tx, map.len());
        for (bundle_type, variant, payload) in map {
            tx.extend([*bundle_type, *variant]);
            compact(&mut tx, payload.len());
            tx.extend(payload);
        }
    }
    tx
}

/// A transparent payload of one PQ output with the given lock header, and
/// optionally one PQ input naming `prev_index` of a null txid.
fn pq_payload(format: u8, scheme: u8, input: Option<u32>) -> Vec<u8> {
    let mut payload = vec![0, 0]; // no legacy inputs or outputs
    compact(&mut payload, usize::from(input.is_some()));
    if let Some(prev_index) = input {
        payload.extend([0; 32]);
        payload.extend(prev_index.to_le_bytes());
        payload.extend(u32::MAX.to_le_bytes());
    }
    payload.push(1);
    payload.extend(5u64.to_le_bytes());
    payload.extend([format, scheme]);
    payload.extend([7; 32]);
    if input.is_some() {
        payload.extend(0u32.to_le_bytes()); // lock time
    }
    payload
}

/// A coinbase payload at `height` with no deposits, data or signals.
fn coinbase_payload(height: u32) -> Vec<u8> {
    let mut payload = height.to_le_bytes().to_vec();
    payload.extend(0u64.to_le_bytes());
    payload.extend([0, 0, 0]);
    payload
}

/// Rules no vector exercises: the map each bundle type may appear in, the
/// one defined variant, the NU8 branch, the defined PQ pair, the null
/// outpoint, and the coinbase height's range.
#[test]
fn unvectored_rules() {
    let parse = |tx: Vec<u8>| RawTransaction::parse(&tx).map(drop);
    let pq = |format, scheme, input| vec![(0, 0, pq_payload(format, scheme, input))];
    assert!(parse(v7_tx(NU8, &[], &pq(0, 1, None), &[])).is_ok());
    assert!(matches!(
        parse(v7_tx(NU7, &[], &pq(0, 1, None), &[])),
        Err(DecodeError::V7BeforeNu8(NU7))
    ));
    assert!(matches!(
        parse(v7_tx(0x1234_5678, &[], &[], &[])),
        Err(DecodeError::BranchId(0x1234_5678))
    ));
    for (format, scheme) in [(0, 0), (0, 2), (1, 1)] {
        assert!(matches!(
            parse(v7_tx(NU8, &[], &pq(format, scheme, None), &[])),
            Err(DecodeError::PqLock { .. })
        ));
    }
    assert!(matches!(
        parse(v7_tx(NU8, &[], &pq(0, 1, Some(u32::MAX)), &[])),
        Err(DecodeError::PqNullOutpoint)
    ));
    assert!(parse(v7_tx(NU8, &[], &pq(0, 1, Some(3)), &[])).is_ok());

    // type 7 is undefined; 5 and 6 are value pool deltas only; 1 has no
    // authorizing data
    assert!(parse(v7_tx(NU8, &[(5, 0, -1), (6, 0, -1)], &[], &[])).is_ok());
    assert!(matches!(
        parse(v7_tx(NU8, &[(7, 0, -1)], &[], &[])),
        Err(DecodeError::BundleType {
            map: BundleMap::ValuePoolDeltas,
            bundle_type: 7
        })
    ));
    for bundle_type in [5, 6, 7] {
        assert!(matches!(
            parse(v7_tx(NU8, &[], &[(bundle_type, 0, vec![0])], &[])),
            Err(DecodeError::BundleType {
                map: BundleMap::Effects,
                ..
            })
        ));
    }
    let coinbase = vec![(1, 0, coinbase_payload(9))];
    assert!(parse(v7_tx(NU8, &[], &coinbase, &[])).is_ok());
    assert!(matches!(
        parse(v7_tx(NU8, &[], &coinbase, &[(1, 0, vec![0])])),
        Err(DecodeError::BundleType {
            map: BundleMap::Auth,
            bundle_type: 1
        })
    ));
    assert!(matches!(
        parse(v7_tx(NU8, &[(5, 1, -1)], &[], &[])),
        Err(DecodeError::BundleVariant {
            bundle_type: 5,
            variant: 1
        })
    ));

    // a coinbase height is 1 to the domain's bound
    assert!(matches!(
        parse(v7_tx(NU8, &[], &[(1, 0, coinbase_payload(0))], &[])),
        Err(DecodeError::Coinbase(_))
    ));
    let high = v7_tx(NU8, &[], &[(1, 0, coinbase_payload(u32::MAX))], &[]);
    assert!(parse(high.clone()).is_ok());
    assert!(matches!(
        parse_transaction(&high),
        Err(DecodeError::Height(_))
    ));
}

/// ZIP 248's bundle-aware parsing rules 2 and 3: a `sighashInfo` names a
/// variant, and variant 0 has no associated data. Another variant parses.
#[test]
fn a_sighash_info_is_checked() {
    let spend = vec![(0, 0, pq_payload(0, 1, Some(3)))];
    let parse = |info: &[u8]| {
        let mut auth = Vec::new();
        compact(&mut auth, info.len());
        auth.extend(info);
        auth.push(0); // an empty input script
        RawTransaction::parse(&v7_tx(NU8, &[], &spend, &[(0, 0, auth)])).map(drop)
    };
    assert!(parse(&[0]).is_ok());
    assert!(parse(&[1]).is_ok());
    assert!(parse(&[1, 9]).is_ok());
    assert!(matches!(parse(&[]), Err(DecodeError::EmptySighashInfo)));
    assert!(matches!(
        parse(&[0, 9]),
        Err(DecodeError::SighashAssociatedData(1))
    ));
}

/// Light verification reads a v7 transaction's anchors from its authorizing
/// data.
#[test]
fn light_checks_v7_anchors() {
    let vectors = valid();
    let vector = |name: &str| {
        let (_, tx, _, _) = vectors.iter().find(|(n, ..)| n == name).expect("vector");
        tx.clone()
    };
    let checked = |tx: &[u8]| {
        let mut r = Reader::new(tx);
        read_transaction(&mut r, true).map(drop)
    };

    let tx = vector("sapling_1spend_2out");
    let mut raw = RawTransaction::parse(&tx).expect("valid");
    raw.sapling.auth.as_mut().expect("auth").anchor = Some([0xff; 32]);
    assert!(matches!(
        checked(&raw.encode_v7().expect("encodes")),
        Err(DecodeError::NonCanonical("Sapling anchor"))
    ));

    let tx = vector("orchard_to_ironwood");
    for ironwood in [false, true] {
        let mut raw = RawTransaction::parse(&tx).expect("valid");
        let bundle = match ironwood {
            true => raw.ironwood.as_mut(),
            false => raw.orchard.as_mut(),
        };
        bundle.and_then(|b| b.auth.as_mut()).expect("auth").anchor = [0xff; 32];
        assert!(matches!(
            checked(&raw.encode_v7().expect("encodes")),
            Err(DecodeError::NonCanonical("Orchard anchor"))
        ));
    }
}

/// A block whose first transaction is a v7 coinbase takes its height from
/// the coinbase bundle; a v7 transaction without one is no coinbase.
#[test]
fn a_block_takes_its_height_from_the_coinbase_bundle() {
    let header = &zebra_test::vectors::MAINNET_BLOCKS[&0][..1487];
    let block = |tx: Vec<u8>| {
        let mut block = header.to_vec();
        block.push(1);
        block.extend(tx);
        block
    };
    let coinbase = v7_tx(NU8, &[], &[(1, 0, coinbase_payload(4_726_000))], &[]);
    let parsed = parse_block(&block(coinbase), false).expect("parses");
    assert_eq!(
        parsed.header.height,
        Height::try_from(4_726_000).expect("in range")
    );
    let payment = v7_tx(NU8, &[], &[(0, 0, pq_payload(0, 1, None))], &[]);
    assert!(matches!(
        parse_block(&block(payment), false),
        Err(DecodeError::NoCoinbaseHeight)
    ));
}

/// The coinbase builder balances: the outputs take the subsidy less the
/// lockbox deposits and the NSM contribution, plus the fees.
#[test]
fn a_built_coinbase_balances_and_round_trips() {
    let amounts = CoinbaseAmounts {
        block_subsidy: 1_000,
        lockbox_deposits: vec![(0, 100), (1, 50)],
        fees: 30,
        nsm_contribution: 20,
    };
    assert_eq!(amounts.coinbase_delta().expect("in range"), 830);
    assert_eq!(amounts.payout().expect("in range"), 860);
    let outputs = vec![RawOutput {
        value: 800,
        script: &[0x51],
    }];
    let pq_outputs = vec![RawPqOutput {
        value: 60,
        format: PQ_FORMAT,
        scheme: PQ_SCHEME,
        commitment: [3; 32],
    }];
    let built = RawTransaction::v7_coinbase(NU8, 77, &amounts, b"zaino", outputs, pq_outputs)
        .expect("builds");
    let v7 = built.v7.as_ref().expect("v7");
    assert_eq!(v7.deltas.iter().map(|delta| delta.value).sum::<i64>(), 0);
    let encoded = built.encode_v7().expect("encodes");
    let parsed = RawTransaction::parse(&encoded).expect("parses");
    assert!(parsed.txid().is_ok());
    assert_eq!(parsed.txid(), built.txid());
    assert_eq!(parsed.auth_digest(), built.auth_digest());
    let domain = parse_transaction(&encoded).expect("decodes");
    let bundle = domain.v7.expect("v7").coinbase.expect("coinbase");
    assert_eq!(u32::from(bundle.block_height), 77);
    assert_eq!(bundle.lockbox_deposits.len(), 2);
    assert_eq!(bundle.coinbase_data, b"zaino");

    // a coinbase with no fees has no fee entry
    let no_fees = CoinbaseAmounts { fees: 0, ..amounts };
    let built = RawTransaction::v7_coinbase(NU8, 77, &no_fees, &[], Vec::new(), Vec::new())
        .expect("builds");
    let types: Vec<u8> = built
        .v7
        .expect("v7")
        .deltas
        .iter()
        .map(|delta| delta.bundle_type)
        .collect();
    assert_eq!(types, [bundle_type::COINBASE]);
}

/// The encoder refuses what the decoder would not read back, and anything
/// that is not v7.
#[test]
fn the_encoder_refuses_what_does_not_decode() {
    let mut tx = RawTransaction::v7(NU8, 0);
    tx.pq_outputs.push(RawPqOutput {
        value: 1,
        format: 3,
        scheme: 1,
        commitment: [0; 32],
    });
    assert!(matches!(
        tx.encode_v7(),
        Err(EncodeError::Invalid(DecodeError::PqLock { .. }))
    ));
    // version 1: no inputs, no outputs, lock time
    let v1 = [1, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    let v1 = RawTransaction::parse(&v1).expect("parses");
    assert!(matches!(v1.encode_v7(), Err(EncodeError::NotV7)));
}

/// A hand-built transaction missing a field its version encodes has no
/// digest and no encoding: an error, never a digest of something else.
#[test]
fn a_missing_field_is_an_error_not_a_default() {
    use super::raw::RawInput;
    let input = |script: Option<&'static [u8]>| RawInput {
        prev_txid: [9; 32],
        prev_index: 0,
        sequence: 0,
        script,
        sighash_info: script.map(|_| &[0u8][..]),
    };

    // an input without the lock time its transaction must carry
    let mut tx = RawTransaction::v7(NU8, 0);
    tx.inputs.push(input(Some(&[0x51])));
    assert_eq!(tx.txid(), Err(DigestError::MissingField("lock time")));
    assert!(matches!(
        tx.encode_v7(),
        Err(EncodeError::MissingField("lock time"))
    ));
    tx.lock_time = Some(0);
    assert!(tx.txid().is_ok() && tx.encode_v7().is_ok());

    // authorizing data for one input and not the other
    tx.inputs.push(input(None));
    assert_eq!(
        tx.auth_digest(),
        Err(DigestError::MissingField("input sighashInfo"))
    );
    assert!(matches!(tx.encode_v7(), Err(EncodeError::MissingAuth(_))));

    // no header field is assumed
    let mut headless = RawTransaction::v7(NU8, 0);
    headless.expiry_height = None;
    assert_eq!(
        headless.txid(),
        Err(DigestError::MissingField("expiry height"))
    );
    headless.version_group_id = None;
    assert_eq!(
        headless.txid(),
        Err(DigestError::MissingField("version group id"))
    );
    assert!(matches!(
        headless.encode_v7(),
        Err(EncodeError::MissingField("version group id"))
    ));
    let mut branchless = RawTransaction::v7(NU8, 0);
    branchless.branch_id = None;
    assert_eq!(
        branchless.auth_digest(),
        Err(DigestError::MissingField("consensus branch id"))
    );
    assert_eq!(
        branchless.txid(),
        Err(DigestError::MissingField("consensus branch id"))
    );
    let mut bare = RawTransaction::v7(NU8, 0);
    bare.v7 = None;
    assert_eq!(bare.txid(), Err(DigestError::MissingField("v7 data")));
}
