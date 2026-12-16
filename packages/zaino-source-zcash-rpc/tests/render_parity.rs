//! `zaino-encoding`'s verbose transaction objects against zebrad's own
//! builder, read back by this crate's parser: what an adapter reading zebrad
//! holds, for v1 to v6. It is here and not in `zaino-encoding` because this
//! crate depends on that one, and a cycle between them could not be published.

use std::collections::HashMap;
use std::sync::Arc;

use zaino_encoding::{render_transaction, Placement, Prevout};
use zaino_primitives::types::rpc::TransactionVerbose;
use zaino_primitives::types::{
    BlockConfirmations, BlockHash, Height, Network, Script, TransparentOutput, Zatoshis,
};
use zebra_chain::block::Block as ZebraBlock;
use zebra_chain::serialization::{ZcashDeserializeInto, ZcashSerialize};
use zebra_chain::transaction::Transaction as ZebraTransaction;
use zebra_test::vectors::{MAINNET_BLOCKS, TESTNET_BLOCKS};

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
