//! The renderer on what only this crate states: the prevout rule and the v7
//! fields. Equality with zebrad's own builder, for v1 to v6, is
//! `zaino-source-zcash-rpc`'s `tests/render_parity.rs`.

use zaino_consensus::branch_id::NU8;
use zaino_primitives::types::rpc::InputVerbose;
use zaino_primitives::types::Network;
use zebra_chain::block::Block as ZebraBlock;
use zebra_chain::serialization::{ZcashDeserializeInto, ZcashSerialize};
use zebra_test::vectors::MAINNET_BLOCKS;

use super::raw::{RawOutput, RawPqOutput, RawTransaction};
use super::*;

const P2PKH: [u8; 25] = [
    0x76, 0xa9, 0x14, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 0x88,
    0xac,
];

/// Prevouts pair with the legacy inputs.
#[test]
fn prevouts_must_pair_with_inputs() {
    let tx = MAINNET_BLOCKS
        .values()
        .flat_map(|bytes| {
            let block: ZebraBlock = bytes.zcash_deserialize_into().expect("vector");
            block.transactions
        })
        .find(|tx| !tx.is_coinbase() && tx.inputs().len() == 1)
        .expect("a one-input spend");
    let bytes = tx.zcash_serialize_to_vec().expect("serializes");
    assert!(matches!(
        render_transaction(&bytes, Placement::Mempool, Some(&[]), Network::Mainnet),
        Err(RenderError::Prevouts {
            inputs: 1,
            prevouts: 0
        })
    ));
}

/// A v7 coinbase: no `vin`, the coinbase bundle, the value pool deltas, PQ
/// outputs numbered after the legacy ones, a zero lock time and its expiry.
#[test]
fn a_v7_coinbase_renders_its_bundle_and_pq_outputs() {
    let amounts = CoinbaseAmounts {
        block_subsidy: 1_000,
        lockbox_deposits: vec![(1, 50)],
        fees: 30,
        nsm_contribution: 0,
    };
    let outputs = vec![RawOutput {
        value: 900,
        script: &P2PKH,
    }];
    let pq_outputs = vec![RawPqOutput {
        value: 80,
        format: PQ_FORMAT,
        scheme: PQ_SCHEME,
        commitment: [3; 32],
    }];
    let built = RawTransaction::v7_coinbase(NU8, 77, &amounts, b"zaino", outputs, pq_outputs)
        .expect("builds");
    let bytes = built.encode_v7().expect("encodes");
    let rendered = render_transaction(&bytes, Placement::Mempool, Some(&[]), Network::Regtest)
        .expect("renders");

    assert_eq!((rendered.version, rendered.overwintered), (7, true));
    assert_eq!(
        rendered.version_group_id,
        Some(vec![0x87, 0x87, 0xa3, 0x20])
    );
    assert!(rendered.inputs.is_empty());
    assert_eq!(rendered.lock_time, 0);
    assert_eq!(rendered.expiry_height.map(u32::from), Some(77));
    assert_eq!(rendered.fee, None, "a coinbase pays no fee");
    assert_eq!(rendered.outputs[0].n, 0);
    assert_eq!(
        rendered.outputs[0].script_pub_key.script_type.as_deref(),
        Some("pubkeyhash")
    );

    let pq = &rendered.pq_outputs[0];
    assert_eq!((pq.n, u64::from(pq.value)), (1, 80));
    assert_eq!(
        (pq.parameter_set.as_str(), pq.format, pq.scheme),
        ("bonsai", 0, 1)
    );
    assert_eq!(pq.commitment, [3; 32]);

    let deltas: Vec<(u32, u32, i64)> = rendered
        .value_pool_deltas
        .expect("a v7 transaction has the list")
        .iter()
        .map(|delta| {
            (
                delta.bundle_type,
                delta.bundle_variant,
                delta.value.as_i64(),
            )
        })
        .collect();
    assert_eq!(deltas, [(0, 0, -980), (1, 0, 950), (5, 0, 30)]);

    let coinbase = rendered.coinbase.expect("the coinbase bundle");
    assert_eq!(coinbase.block_height, 77);
    assert_eq!(u64::from(coinbase.block_subsidy), 1_000);
    assert_eq!(coinbase.lockbox_deposits.len(), 1);
    assert_eq!(coinbase.lockbox_deposits[0].lockbox_id, 1);
    assert_eq!(coinbase.coinbase_data, b"zaino");
    assert_eq!(coinbase.miner_poll, None);

    let raw = RawTransaction::parse(&bytes).expect("parses");
    let mut displayed = raw.auth_digest().expect("digests");
    displayed.reverse();
    assert_eq!(rendered.auth_digest, Some(displayed));
    assert_eq!(Ok(<[u8; 32]>::from(rendered.txid)), raw.txid());
}

/// The upstream v7 vectors render: a PQ spend shows its input script and no
/// disassembly, a stated fee needs no PQ prevouts, and an earlier version
/// has neither v7 list.
#[test]
fn the_v7_vectors_render() {
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(include_str!("test_vectors/zip_0248_tx.json")).expect("valid JSON");
    let mut pq_spends = 0;
    for row in rows.iter().skip(2) {
        let name = row[0].as_str().expect("scenario");
        let bytes = hex::decode(row[2].as_str().expect("tx")).expect("hex");
        let raw = RawTransaction::parse(&bytes).expect("valid");
        let prevouts = vec![None; raw.inputs.len()];
        let rendered = render_transaction(
            &bytes,
            Placement::Mempool,
            Some(&prevouts),
            Network::Mainnet,
        )
        .unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(rendered.version, 7, "{name}");
        assert_eq!(rendered.pq_inputs.len(), raw.pq_inputs.len(), "{name}");
        assert_eq!(rendered.coinbase.is_some(), raw.is_coinbase(), "{name}");
        assert_eq!(
            rendered.value_pool_deltas.as_ref().map(Vec::len),
            raw.v7.as_ref().map(|v7| v7.deltas.len()),
            "{name}"
        );
        assert!(
            rendered
                .inputs
                .iter()
                .all(|input| matches!(input, InputVerbose::Spend { .. })),
            "{name}: a v7 transaction has no coinbase input"
        );
        // with no legacy input every prevout is known, so a non-coinbase
        // shows its stated fee
        if raw.inputs.is_empty() && !raw.is_coinbase() {
            let stated = raw.v7.as_ref().expect("v7").delta(bundle_type::FEE);
            assert_eq!(
                rendered.fee.map(u64::from),
                Some(stated.unsigned_abs()),
                "{name}"
            );
        }
        for (input, raw) in rendered.pq_inputs.iter().zip(&raw.pq_inputs) {
            assert_eq!(Some(input.script_sig.as_slice()), raw.script, "{name}");
            pq_spends += 1;
        }
    }
    assert!(pq_spends > 0, "no PQ spend rendered");
}
