//! PQ transparent coins through the service, on a chain that crosses NU8:
//! `getblockdeltas` and `getspentinfo` answered from Zaino's own indexes and
//! equal to the fake validator's, and a PQ spend found in the mempool.

mod common;

use std::collections::HashSet;
use std::sync::{Arc, OnceLock};

use common::{config, eventually, local, validator_backed};
use zaino_primitives::types::rpc::{SpentInfo, SpentOutpoint};
use zaino_primitives::types::{InputList, TransactionId};
use zaino_service::{Service, Spend};
use zaino_source::{OneShotGetBlockDeltas as _, OneShotGetSpentInfo as _};
use zaino_source_mock::{
    Activations, BlockSpec, ChainBuilder, MockBlock, MockChain, NodeFacts, Upgrade,
};

const NU8_AT: u32 = 121;
const TIP: u32 = 160;

fn activations() -> Activations {
    Activations::through(Upgrade::Nu7, 1).at(Upgrade::Nu8, NU8_AT)
}

/// From NU8 every block spends a legacy output, funds two PQ coins and
/// spends one the block before it funded.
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
    MockChain::new(facts, blocks.clone())
}

/// The PQ coin the block at `at` spends, and its spender.
fn pq_spend(chain: &MockChain, at: u32) -> (SpentOutpoint, TransactionId) {
    let block = chain.block_at(at).expect("held");
    let spender = block
        .block
        .transactions()
        .iter()
        .find(|tx| !tx.transparent.pq_inputs.is_empty())
        .expect("a PQ spend");
    let input = &spender.transparent.pq_inputs[0];
    let spent = SpentOutpoint {
        txid: input.prev_txid,
        index: input.prev_index,
    };
    (spent, spender.txid)
}

/// `getblockdeltas` over blocks with PQ inputs and outputs is composed
/// locally and equals the validator's, PQ lists included.
#[tokio::test]
async fn block_deltas_carry_pq_inputs_and_outputs() {
    let chain = chain();
    let service = local(&chain).await;
    let snapshot = service.snapshot();
    let mut expected = Vec::new();
    // before NU8, its first blocks, and the tip
    for h in [NU8_AT - 1, NU8_AT, NU8_AT + 1, NU8_AT + 20, TIP] {
        let hash = chain.block_at(h).expect("held").hash();
        let deltas = chain.get_block_deltas(hash).await.expect("the validator's");
        expected.push((h, hash, deltas));
    }
    let pq = |deltas: &zaino_primitives::types::rpc::BlockDeltas| {
        let lists = deltas.deltas.iter();
        lists.fold((0, 0), |(inputs, outputs), delta| {
            (
                inputs + delta.pq_inputs.len(),
                outputs + delta.pq_outputs.len(),
            )
        })
    };
    assert_eq!(pq(&expected[0].2), (0, 0));
    assert_eq!(pq(&expected[1].2), (0, 2), "NU8's first block only funds");
    assert_eq!(pq(&expected[2].2), (1, 2));
    let asked = chain.calls("get_block_deltas");
    for (h, hash, expected) in expected {
        assert_eq!(
            snapshot.block_deltas(hash).await.expect("answers"),
            Some(expected),
            "{h}"
        );
    }
    assert_eq!(chain.calls("get_block_deltas"), asked, "local");
}

/// `getspentinfo` for a spent PQ coin names the PQ input that spent it,
/// from the spend index, as the validator's own answer does.
#[tokio::test]
async fn a_mined_pq_spend_names_its_input_list() {
    let chain = chain();
    let service = local(&chain).await;
    let snapshot = service.snapshot();
    for at in [NU8_AT + 1, NU8_AT + 20, TIP] {
        let (spent, spender) = pq_spend(&chain, at);
        let validators = chain.get_spent_info(spent).await.expect("spent");
        assert_eq!(
            validators,
            SpentInfo {
                txid: spender,
                index: 0,
                input_list: InputList::Pq,
                height: at.try_into().expect("small"),
            }
        );
        let asked = chain.calls("get_spent_info");
        assert_eq!(
            snapshot.spent_info(spent).await.expect("answers"),
            Some(Spend::Mined(validators)),
            "{at}"
        );
        assert_eq!(chain.calls("get_spent_info"), asked, "local");
    }
}

/// A PQ coin spent by a transaction still in the mempool is answered from
/// the mempool, by its PQ input.
#[tokio::test]
async fn a_mempool_pq_spend_names_its_input_list() {
    const SERVED: u32 = TIP - 5;
    let chain = chain();
    chain.serve_to(SERVED);
    let service = Service::spawn(Arc::new(chain.clone()), config(validator_backed()))
        .await
        .expect("spawns");
    let pending: HashSet<TransactionId> = chain
        .block_at(SERVED + 1)
        .expect("held")
        .block
        .transactions()
        .iter()
        .skip(1)
        .map(|tx| tx.txid)
        .collect();
    assert!(
        eventually(|| {
            let snapshot = service.snapshot();
            u32::from(snapshot.tip().height) == SERVED
                && snapshot
                    .mempool_txids()
                    .iter()
                    .copied()
                    .collect::<HashSet<_>>()
                    == pending
                && snapshot.mempool_stream(true).is_some()
        })
        .await,
        "the mempool holds the next block's transactions"
    );
    let snapshot = service.snapshot();
    let (spent, spender) = pq_spend(&chain, SERVED + 1);
    assert_eq!(
        snapshot.spent_info(spent).await.expect("answers"),
        Some(Spend::Mempool {
            txid: spender,
            index: 0,
            input_list: InputList::Pq,
        })
    );
    // a v7 transaction's entry carries the fee it states
    let entries = snapshot.mempool_entries(&[]).expect("coherent");
    assert!(!entries.is_empty());
    assert!(
        entries
            .iter()
            .all(|entry| entry.compact.fee.map(u64::from) == Some(1_000)),
        "every pending transaction is v7 and states its fee"
    );
}
