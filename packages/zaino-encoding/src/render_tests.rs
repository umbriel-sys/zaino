//! The renderer against its oracle. For v1–v6 that is zebrad's own builder,
//! read back by the zcash RPC adapter's parser: what an adapter reading
//! zebrad holds. For v7 it is the field layout of Zakura's builder, pinned
//! here by hand until a Zakura capture can stand in.

use std::collections::HashMap;
use std::sync::Arc;

use zaino_consensus::branch_id::NU8;
use zaino_primitives::types::rpc::{InputVerbose, TransactionVerbose};
use zaino_primitives::types::{
    BlockConfirmations, BlockHash, Height, Network, Script, TransparentOutput, Zatoshis,
};
use zebra_chain::block::Block as ZebraBlock;
use zebra_chain::serialization::{ZcashDeserializeInto, ZcashSerialize};
use zebra_chain::transaction::Transaction as ZebraTransaction;
use zebra_test::vectors::{MAINNET_BLOCKS, TESTNET_BLOCKS};

use super::raw::{RawOutput, RawPqOutput, RawTransaction};
use super::*;

const MAX_MONEY: u64 = 21_000_000 * 100_000_000;
/// A P2PKH script: every prevout the tests invent pays it.
const P2PKH: [u8; 25] = [
    0x76, 0xa9, 0x14, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 0x88,
    0xac,
];

/// zebrad's object as the zcash RPC adapter reads it.
fn read_back(object: &zebra_rpc::client::TransactionObject) -> TransactionVerbose {
    let json = serde_json::to_value(object).expect("serializes");
    zaino_source_zcash_rpc::parse_transaction_object(&json)
        .unwrap_or_else(|error| panic!("the adapter reads zebrad: {error}"))
}

/// Equality, failing with the first lines that differ rather than two
/// whole objects.
#[track_caller]
fn assert_same(rendered: &TransactionVerbose, expected: &TransactionVerbose, name: &str) {
    if rendered == expected {
        return;
    }
    let (rendered, expected) = (format!("{rendered:#?}"), format!("{expected:#?}"));
    let lines: Vec<&str> = rendered.lines().collect();
    let differing: Vec<String> = lines
        .iter()
        .zip(expected.lines())
        .enumerate()
        .filter(|(_, (rendered, expected))| *rendered != expected)
        .take(3)
        .map(|(at, (rendered, expected))| {
            let cut = |line: &str| line.trim().chars().take(160).collect::<String>();
            // the nearest named field above the difference
            let field = lines[..=at]
                .iter()
                .rev()
                .find(|line| line.contains(": "))
                .map_or(String::new(), |line| cut(line));
            format!(
                "\n  in `{field}`\n  rendered: {}\n  expected: {}",
                cut(rendered),
                cut(expected)
            )
        })
        .collect();
    panic!("{name}: differs from zebrad{}", differing.concat());
}

fn zebra_network(network: Network) -> zebra_chain::parameters::Network {
    match network {
        Network::Mainnet => zebra_chain::parameters::Network::Mainnet,
        _ => zebra_chain::parameters::Network::new_default_testnet(),
    }
}

/// Every transaction of zebra's block vectors with its network, block and
/// height.
fn vector_transactions() -> Vec<(Network, Arc<ZebraBlock>, u32, Arc<ZebraTransaction>)> {
    let main = MAINNET_BLOCKS
        .iter()
        .map(|(h, b)| (Network::Mainnet, *h, *b));
    let test = TESTNET_BLOCKS
        .iter()
        .map(|(h, b)| (Network::PubTestnet, *h, *b));
    main.chain(test)
        .flat_map(|(network, height, bytes)| {
            let block: Arc<ZebraBlock> = bytes.zcash_deserialize_into().expect("vector");
            let txs = block.transactions.clone();
            txs.into_iter()
                .map(move |tx| (network, Arc::clone(&block), height, tx))
        })
        .collect()
}

/// A prevout for every legacy input of `tx`, of values that cover any
/// output total, and the same outputs as zebra's spent-output map.
fn invented_prevouts(
    tx: &ZebraTransaction,
) -> (
    Vec<Option<Prevout>>,
    HashMap<zebra_chain::transparent::OutPoint, zebra_chain::transparent::Utxo>,
) {
    let inputs = tx.inputs().len().max(1) as u64;
    let value = MAX_MONEY / inputs;
    let mut spent = HashMap::new();
    let prevouts = tx
        .inputs()
        .iter()
        .map(|input| {
            let outpoint = input.outpoint()?;
            let output = zebra_chain::transparent::Output {
                value: zebra_chain::amount::Amount::try_from(value).expect("in range"),
                lock_script: zebra_chain::transparent::Script::new(&P2PKH),
            };
            let utxo =
                zebra_chain::transparent::Utxo::new(output, zebra_chain::block::Height(7), true);
            spent.insert(outpoint, utxo);
            Some(Prevout {
                output: TransparentOutput {
                    value: Zatoshis::new(value).expect("in range"),
                    script: Script::new(P2PKH.to_vec()),
                },
                height: Height::try_from(7).expect("small"),
                coinbase: true,
            })
        })
        .collect();
    (prevouts, spent)
}

/// At every placement and at verbosity 2 and 3, the renderer's object is
/// zebrad's for every vector transaction, v1 to v5.
#[test]
fn every_vector_transaction_renders_as_zebrad() {
    let (mut count, mut fees, mut versions) = (0, 0, std::collections::BTreeSet::new());
    for (network, block, height, tx) in vector_transactions() {
        let bytes = tx.zcash_serialize_to_vec().expect("serializes");
        let zebra_net = zebra_network(network);
        let hash = block.hash();
        let block_hash = BlockHash::from(hash.0);
        let time = block.header.time.timestamp();
        let name = format!("{network:?} {height} {}", tx.hash());
        let zebra = |height, confirmations, time, hash, active| {
            zebra_rpc::client::TransactionObject::from_transaction(
                Arc::clone(&tx),
                height,
                confirmations,
                &zebra_net,
                time,
                hash,
                Some(active),
                tx.hash(),
            )
        };
        let best = Placement::BestChain {
            height: Height::try_from(height).expect("vector height"),
            confirmations: BlockConfirmations::Confirmed(3.try_into().expect("non-zero")),
            block_hash,
            time,
        };
        let zebra_height = Some(zebra_chain::block::Height(height));
        let zebra_time = Some(block.header.time);

        // verbosity 2, best chain
        let expected = read_back(&zebra(zebra_height, Some(3), zebra_time, Some(hash), true));
        let rendered = render_transaction(&bytes, best, None, network).expect("renders");
        assert_same(&rendered, &expected, &name);
        versions.insert(rendered.version);

        // a side-chain block as `getblock` and as `getrawtransaction` place it
        for side_time in [zebra_time, None] {
            let expected = read_back(&zebra(None, None, side_time, Some(hash), false));
            let placement = Placement::SideChain {
                block_hash,
                time: side_time.map(|time| time.timestamp()),
            };
            let rendered = render_transaction(&bytes, placement, None, network).expect("renders");
            assert_same(&rendered, &expected, &format!("{name}: side chain"));
        }

        // the mempool
        let expected = read_back(&zebra(None, None, None, None, false));
        let rendered =
            render_transaction(&bytes, Placement::Mempool, None, network).expect("renders");
        assert_same(&rendered, &expected, &format!("{name}: mempool"));

        // verbosity 3: every prevout, then one missing
        let (prevouts, spent) = invented_prevouts(&tx);
        let mut object = zebra(zebra_height, Some(3), zebra_time, Some(hash), true);
        object.add_prevouts(&tx, &spent, &zebra_net);
        let expected = read_back(&object);
        let rendered = render_transaction(&bytes, best, Some(&prevouts), network).expect("renders");
        assert_same(&rendered, &expected, &format!("{name}: prevouts"));
        fees += usize::from(rendered.fee.is_some());

        if let Some(outpoint) = tx.inputs().first().and_then(|input| input.outpoint()) {
            let (mut prevouts, mut spent) = (prevouts, spent);
            prevouts[0] = None;
            spent.remove(&outpoint);
            let mut object = zebra(zebra_height, Some(3), zebra_time, Some(hash), true);
            object.add_prevouts(&tx, &spent, &zebra_net);
            let expected = read_back(&object);
            let rendered =
                render_transaction(&bytes, best, Some(&prevouts), network).expect("renders");
            assert_same(&rendered, &expected, &format!("{name}: a missing prevout"));
            assert_eq!(rendered.fee, None, "{name}");
        }
        count += 1;
    }
    assert!(
        count > 100 && fees > 10,
        "{count} transactions, {fees} fees"
    );
    assert!(
        (1..=5).all(|version| versions.contains(&version)),
        "versions compared: {versions:?}"
    );
}

/// `zcash_primitives`' arbitrary transactions under every branch zebra
/// parses, v6 with Ironwood included, render as zebrad's.
#[test]
fn arbitrary_transactions_render_as_zebrad() {
    use proptest::strategy::{Strategy as _, ValueTree as _};
    use zcash_primitives::transaction::testing::arb_tx;
    use zcash_protocol::consensus::BranchId;
    let mut runner = proptest::test_runner::TestRunner::deterministic();
    let (mut compared, mut v6, mut ironwood) = (0, 0, 0);
    for branch in [
        BranchId::Sapling,
        BranchId::Canopy,
        BranchId::Nu5,
        BranchId::Nu6_2,
        BranchId::Nu6_3,
        BranchId::Nu7,
    ] {
        for _ in 0..12 {
            let tx = arb_tx(branch)
                .new_tree(&mut runner)
                .expect("strategy")
                .current();
            let mut bytes = Vec::new();
            tx.write(&mut bytes).expect("writes");
            let Ok(zebra) = bytes.zcash_deserialize_into::<ZebraTransaction>() else {
                continue;
            };
            let zebra = Arc::new(zebra);
            // zebra's own serialization: a generated bundle need not survive
            // a write and read unchanged
            let bytes = zebra.zcash_serialize_to_vec().expect("serializes");
            let object = zebra_rpc::client::TransactionObject::from_transaction(
                Arc::clone(&zebra),
                None,
                None,
                &zebra_chain::parameters::Network::Mainnet,
                None,
                None,
                Some(false),
                zebra.hash(),
            );
            let json = serde_json::to_value(&object).expect("serializes");
            // a generated expiry height can be past the domain's bound, which
            // the adapter refuses
            let Ok(expected) = zaino_source_zcash_rpc::parse_transaction_object(&json) else {
                continue;
            };
            let rendered = render_transaction(&bytes, Placement::Mempool, None, Network::Mainnet)
                .unwrap_or_else(|error| panic!("{branch:?}: {error}"));
            assert_same(&rendered, &expected, &format!("{branch:?}"));
            compared += 1;
            v6 += usize::from(rendered.version == 6);
            ironwood += usize::from(rendered.ironwood.is_some());
        }
    }
    assert!(
        compared >= 20 && v6 > 0 && ironwood > 0,
        "{compared} compared, {v6} v6, {ironwood} with Ironwood"
    );
}

/// Prevouts pair with the legacy inputs.
#[test]
fn prevouts_must_pair_with_inputs() {
    let (network, _, _, tx) = vector_transactions()
        .into_iter()
        .find(|(_, _, _, tx)| !tx.is_coinbase() && tx.inputs().len() == 1)
        .expect("a one-input spend");
    let bytes = tx.zcash_serialize_to_vec().expect("serializes");
    assert!(matches!(
        render_transaction(&bytes, Placement::Mempool, Some(&[]), network),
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
