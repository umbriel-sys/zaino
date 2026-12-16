//! PQ transparent coins (ZIP 273) through the whole read path: the store's
//! folds to its tip and the chain head's above it, on a chain that crosses
//! NU8 and funds and spends PQ coins on both sides of the seam. The oracle
//! is the fake validator's own answers, and for the output set a fold made
//! here from the chain's blocks.

mod common;

use std::collections::HashMap;
use std::sync::OnceLock;

use common::{block_at, height, rig, Rig};
use zaino_chain::{
    AddressRead as _, ChainScope, ChainViewConfig, PrevoutRead as _, SpendRead as _, SpendStatus,
    TxOutSetRead as _,
};
use zaino_primitives::txout_commitment::{commitment_address, TxOutSetAccumulator};
use zaino_primitives::types::{
    CoinAddress, InputList, Network, Outpoint, PqLookupAddress, TransactionId, TransparentAddress,
    TransparentCoin,
};
use zaino_source::UtxoPage;
use zaino_source_mock::{
    address_of, Activations, BlockSpec, ChainBuilder, LockboxStreams, MockBlock, MockChain,
    NodeFacts, Upgrade, MINER_SCRIPT, RECIPIENT_SCRIPT,
};

const NU8_AT: u32 = 121;
const TIP: u32 = 200;
/// The store's tip: PQ coins are funded and spent on both sides of it.
const STORE_TOP: u32 = TIP - 50;

fn activations() -> Activations {
    Activations::through(Upgrade::Nu7, 1)
        .at(Upgrade::Nu8, NU8_AT)
        .with_lockbox_streams(LockboxStreams {
            deferred: 12,
            fdldf: 8,
        })
}

/// From NU8 every block spends a legacy output, funds two PQ coins, spends
/// one the block before it funded, and deposits into both lockboxes.
fn chain() -> MockChain {
    static BLOCKS: OnceLock<Vec<MockBlock>> = OnceLock::new();
    let blocks = BLOCKS.get_or_init(|| {
        let before = ChainBuilder::with(NodeFacts::regtest(), activations())
            .matured()
            .blocks(NU8_AT - 101);
        (NU8_AT..=TIP)
            .fold(before, |builder, _| {
                builder.block(BlockSpec {
                    spends: 1,
                    pq_funds: 2,
                    pq_spends: 1,
                    ..BlockSpec::default()
                })
            })
            .into_blocks()
    });
    let mut facts = NodeFacts::regtest();
    facts.upgrades = activations().upgrades();
    facts.lockbox_streams = activations().lockbox_streams();
    MockChain::new(facts, blocks.clone())
}

/// The store to [`STORE_TOP`] and an extended head above it.
async fn local() -> Rig {
    rig(chain())
        .scheduled(&activations())
        .store_to(STORE_TOP)
        .extended_head()
        .build()
        .await
}

/// Every PQ coin the chain creates: its outpoint and the lookup address of
/// its lock, in chain order.
fn pq_coins(chain: &MockChain) -> Vec<(Outpoint, PqLookupAddress, u32)> {
    let mut coins = Vec::new();
    for h in NU8_AT..=TIP {
        for tx in block_at(chain, h).block.transactions() {
            for (index, output) in tx.transparent.pq_coins() {
                let address = PqLookupAddress::from_key(output.lock.key(), Network::Regtest)
                    .expect("encodes");
                let outpoint = Outpoint {
                    txid: tx.txid,
                    index,
                };
                coins.push((outpoint, address, h));
            }
        }
    }
    coins
}

fn legacy(script: &[u8]) -> CoinAddress {
    TransparentAddress::try_new(address_of(script, Network::Regtest).expect("standard"))
        .expect("valid")
        .into()
}

/// Balance, UTXOs, txids and deltas of PQ lookup addresses, alone and beside
/// legacy ones, equal the validator's without asking it.
#[tokio::test]
async fn pq_address_reads_match_the_validator() {
    let local = local().await;
    // the head without extensions: every address read is the validator's
    let reference = rig(chain())
        .scheduled(&activations())
        .store_to(STORE_TOP)
        .build()
        .await;
    let source = chain();
    let snapshot = local
        .view_over(source.clone(), ChainViewConfig::default())
        .snapshot();
    let expected = reference.view().snapshot();

    let coins = pq_coins(&local.chain);
    assert!(coins.len() > 100, "{} PQ coins", coins.len());
    let at = |wanted: u32| {
        let coin = coins.iter().find(|(_, _, h)| *h == wanted);
        CoinAddress::Pq(coin.expect("a coin at that height").1.clone())
    };
    let every: Vec<CoinAddress> = coins
        .iter()
        .map(|(_, address, _)| CoinAddress::Pq(address.clone()))
        .collect();
    let mut mixed = every.clone();
    mixed.extend([legacy(&MINER_SCRIPT), legacy(&RECIPIENT_SCRIPT)]);
    let queries = [
        // funded below the store's tip, at it, and in the window
        vec![at(NU8_AT)],
        vec![at(STORE_TOP)],
        vec![at(STORE_TOP + 1)],
        vec![at(TIP)],
        every,
        mixed,
    ];
    let ranges = [
        (0, TIP),
        (NU8_AT, STORE_TOP),
        (STORE_TOP - 5, STORE_TOP + 5),
        (STORE_TOP + 1, TIP),
    ];
    let mut held = 0;
    for addresses in &queries {
        let named = addresses.len();
        let balance = snapshot.address_balance(addresses).await.expect("answered");
        assert_eq!(
            balance,
            expected.address_balance(addresses).await.expect("answered"),
            "balance of {named} addresses"
        );
        held += u64::from(balance.balance);
        for page in [
            UtxoPage::default(),
            UtxoPage::new(height(STORE_TOP), 3).expect("in range"),
        ] {
            let utxos = snapshot.address_utxos(addresses, page).await;
            assert_eq!(
                utxos.expect("answered"),
                expected
                    .address_utxos(addresses, page)
                    .await
                    .expect("answered"),
                "UTXOs of {named} addresses {page:?}"
            );
        }
        for (start, end) in ranges {
            let (start, end) = (height(start), height(end));
            let deltas = snapshot.address_deltas(addresses, start, end).await;
            assert_eq!(
                deltas.expect("answered"),
                expected
                    .address_deltas(addresses, start, end)
                    .await
                    .expect("answered"),
                "deltas of {named} addresses over {start}..={end}"
            );
            let txids = snapshot.address_txids(addresses, start, end).await;
            assert_eq!(
                txids.expect("answered"),
                expected
                    .address_txids(addresses, start, end)
                    .await
                    .expect("answered"),
                "txids of {named} addresses over {start}..={end}"
            );
        }
    }
    assert!(held > 0, "some PQ coin is unspent");
    let asked = source.call_log().iter().any(|call| {
        [
            "get_address_balance",
            "get_address_utxos",
            "get_address_txids",
            "get_address_deltas",
        ]
        .contains(&call.port)
    });
    assert!(!asked, "answered without the validator");
}

/// A PQ outpoint resolves to its PQ coin, and its spender is a PQ input,
/// from the store and from the window alike.
#[tokio::test]
async fn pq_outpoints_resolve_and_name_their_spenders() {
    let local = local().await;
    let snapshot = local.view().snapshot();
    let coins = pq_coins(&local.chain);
    let outpoints: Vec<Outpoint> = coins.iter().map(|(outpoint, _, _)| *outpoint).collect();

    // what the chain's own blocks say spent each coin
    let mut spenders: HashMap<Outpoint, (TransactionId, u32, u32)> = HashMap::new();
    for h in NU8_AT..=TIP {
        for tx in block_at(&local.chain, h).block.transactions() {
            for (input, spent) in (0u32..).zip(&tx.transparent.pq_inputs) {
                let outpoint = Outpoint {
                    txid: spent.prev_txid,
                    index: spent.prev_index,
                };
                spenders.insert(outpoint, (tx.txid, input, h));
            }
        }
    }
    assert!(spenders.keys().any(|outpoint| {
        coins
            .iter()
            .any(|(coin, _, h)| coin == outpoint && *h <= STORE_TOP)
    }));

    let found = snapshot
        .previous_outputs(&outpoints)
        .await
        .expect("answered");
    for ((outpoint, _, h), coin) in coins.iter().zip(&found) {
        let created = block_at(&local.chain, *h);
        let tx = created.block.transactions().iter();
        let tx = tx.clone().find(|tx| tx.txid == outpoint.txid);
        let expected = tx.and_then(|tx| tx.transparent.coin(outpoint.index));
        assert!(matches!(expected, Some(TransparentCoin::Pq(_))));
        assert_eq!(coin, &expected, "coin at {h}");
    }

    let statuses = snapshot
        .outpoint_spenders(&outpoints, ChainScope::FullChain)
        .await
        .expect("answered");
    let (mut spent, mut unspent) = (0, 0);
    for (outpoint, status) in outpoints.iter().zip(statuses) {
        match spenders.get(outpoint) {
            Some((txid, input, h)) => {
                assert_eq!(
                    status,
                    SpendStatus::SpentBy {
                        txid: *txid,
                        input_index: *input,
                        list: InputList::Pq,
                        height: height(*h),
                    }
                );
                spent += 1;
            }
            None => {
                assert_eq!(status, SpendStatus::Unspent);
                unspent += 1;
            }
        }
    }
    assert!(spent > 0 && unspent > 0, "{spent} spent, {unspent} unspent");
}

/// The output set at the tip counts every unspent PQ coin under its own
/// entry: equal to a fold over the chain's blocks made here.
#[tokio::test]
async fn the_output_set_counts_pq_coins() {
    let local = local().await;
    let composed = local
        .builder()
        .serving_txout_set()
        .build()
        .snapshot()
        .txout_set()
        .await
        .expect("contiguous coverage is serviceable");

    let mut expected = TxOutSetAccumulator::empty();
    let mut unspent: HashMap<Outpoint, TransparentCoin> = HashMap::new();
    let mut remaining: HashMap<TransactionId, u32> = HashMap::new();
    let mut pq_bytes = 0u64;
    // the genesis coinbase is in no output set
    for h in 1..=TIP {
        for tx in block_at(&local.chain, h).block.transactions() {
            let transparent = &tx.transparent;
            for input in transparent.inputs.iter().chain(&transparent.pq_inputs) {
                let outpoint = Outpoint {
                    txid: input.prev_txid,
                    index: input.prev_index,
                };
                match unspent.remove(&outpoint).expect("an unspent coin") {
                    TransparentCoin::Legacy(output) => expected
                        .apply_removed_output(
                            &outpoint,
                            output.value,
                            &commitment_address(output.script.as_bytes()),
                        )
                        .expect("counted"),
                    TransparentCoin::Pq(output) => {
                        pq_bytes -= 78;
                        expected
                            .apply_removed_pq_output(&outpoint, &output)
                            .expect("counted")
                    }
                }
                let left = remaining.get_mut(&outpoint.txid).expect("counted");
                *left -= 1;
                if *left == 0 {
                    remaining.remove(&outpoint.txid);
                }
            }
            for (index, coin) in transparent.coins() {
                let outpoint = Outpoint {
                    txid: tx.txid,
                    index,
                };
                match &coin {
                    TransparentCoin::Legacy(output) => expected
                        .apply_added_output(
                            &outpoint,
                            output.value,
                            &commitment_address(output.script.as_bytes()),
                        )
                        .expect("counted"),
                    TransparentCoin::Pq(output) => {
                        pq_bytes += 78;
                        expected
                            .apply_added_pq_output(&outpoint, output)
                            .expect("counted")
                    }
                }
                unspent.insert(outpoint, coin);
                *remaining.entry(tx.txid).or_default() += 1;
            }
        }
    }
    expected.transactions = remaining.len() as u64;
    let pq_coins = pq_bytes / 78;
    assert!(pq_coins > 0, "some PQ coin is unspent at the tip");
    assert_eq!(
        expected.bytes_serialized,
        (expected.transaction_outputs - pq_coins) * 65 + pq_bytes
    );
    assert_eq!(composed, expected);
}
