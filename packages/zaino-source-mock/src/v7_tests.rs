//! A chain across NU8: v7 coinbases and spends, PQ funding and spending,
//! lockbox deposits, and what the ports answer for them.

use zaino_consensus::branch_id::NU8;
use zaino_encoding::raw::{RawTransaction, TxVersion};
use zaino_encoding::DecodeError;
use zaino_primitives::types::rpc::{InputVerbose, TransactionVerbosity};
use zaino_primitives::types::{
    BlockTransactions, BlockVerbosity, Height, ShieldedPool, ValuePoolBalance,
};
use zaino_source::{
    OneShotGetBlockDeltas as _, OneShotGetBlockVerbose as _, OneShotGetBlockchainInfo as _,
    OneShotGetTransaction as _, QueryError, TransactionAnswer,
};

use crate::builder::FEE;
use crate::{
    Activations, BlockSpec, ChainBuilder, MockBlock, MockChain, NodeFacts, Upgrade,
    COINBASE_OUTPUT, FAN,
};

/// NU8's first block.
const NU8_AT: u32 = 103;
const DEFERRED: u64 = 500;
const FDLDF: u64 = 300;
/// What one coinbase pays.
const COINBASE_PAID: u64 = FAN as u64 * COINBASE_OUTPUT + (FAN as u64 * (FAN as u64 - 1)) / 2;

fn height(h: u32) -> Height {
    Height::try_from(h).expect("a valid height")
}

/// Through NU7 from height 1, NU8 from [`NU8_AT`]: two blocks before it,
/// then a block funding two PQ coins and depositing into both lockboxes, a
/// block spending one PQ coin and funding another beside Ironwood notes,
/// and an empty block.
fn across_nu8() -> ChainBuilder {
    let activations = Activations::through(Upgrade::Nu7, 1).at(Upgrade::Nu8, NU8_AT);
    ChainBuilder::with(NodeFacts::regtest(), activations)
        .matured()
        .blocks(2)
        .block(BlockSpec {
            spends: 1,
            pq_funds: 2,
            deferred: DEFERRED,
            fdldf: FDLDF,
            ..BlockSpec::default()
        })
        .block(
            BlockSpec {
                pq_spends: 1,
                pq_funds: 1,
                ..BlockSpec::default()
            }
            .notes(ShieldedPool::Ironwood, 2),
        )
        .block(BlockSpec::default())
}

fn raw_transactions(block: &MockBlock) -> Vec<RawTransaction<'_>> {
    let raw = block.raw.as_ref().expect("built with bytes");
    raw.transactions
        .iter()
        .map(|bytes| RawTransaction::parse(bytes).expect("the builder's bytes parse"))
        .collect()
}

fn pool<'a>(pools: &'a [ValuePoolBalance], id: &str) -> &'a ValuePoolBalance {
    pools
        .iter()
        .find(|pool| pool.id == id)
        .unwrap_or_else(|| panic!("no {id} pool"))
}

async fn objects(
    chain: &MockChain,
    at: u32,
) -> Vec<zaino_primitives::types::rpc::TransactionVerbose> {
    let block = chain
        .get_block_verbose(height(at), BlockVerbosity::TransactionsWithPrevouts)
        .await
        .expect("answered");
    match block.transactions {
        BlockTransactions::Objects(objects) => objects,
        BlockTransactions::Ids(_) => panic!("verbosity 3 answers objects"),
    }
}

/// From NU8 the coinbase and every spend are v7, a transaction adding notes
/// stays v6, and each v7 transaction's value pool deltas sum to zero.
#[test]
fn nu8_blocks_mix_v7_with_earlier_versions() {
    let blocks = across_nu8().into_blocks();
    let before = raw_transactions(&blocks[NU8_AT as usize - 1]);
    assert!(before.iter().all(|tx| tx.version == TxVersion::V5));

    let first = raw_transactions(&blocks[NU8_AT as usize]);
    assert_eq!(first.len(), 4, "a coinbase, a spend and two PQ fundings");
    assert!(first.iter().all(|tx| tx.version == TxVersion::V7));
    assert!(first[0].is_coinbase() && first[0].inputs.is_empty());
    assert_eq!(
        first[0].expiry_height,
        Some(NU8_AT),
        "consensus: the block's height"
    );

    let second = raw_transactions(&blocks[NU8_AT as usize + 1]);
    let versions: Vec<TxVersion> = second.iter().map(|tx| tx.version).collect();
    assert_eq!(
        versions,
        [TxVersion::V7, TxVersion::V7, TxVersion::V7, TxVersion::V6],
        "a coinbase, a PQ funding, a PQ spend, and the Ironwood notes"
    );
    for tx in first.iter().chain(&second) {
        let Some(v7) = &tx.v7 else { continue };
        assert_eq!(v7.deltas.iter().map(|delta| delta.value).sum::<i64>(), 0);
    }
}

/// The coinbase bundle states the height, the lockbox deposits and a
/// subsidy covering what the coinbase pays and deposits; the block's fees
/// are its fee delta and leave circulation.
#[test]
fn the_coinbase_bundle_states_its_amounts() {
    let blocks = across_nu8().into_blocks();
    let block = &blocks[NU8_AT as usize].block;
    let v7 = block.transactions()[0].v7.as_ref().expect("a v7 coinbase");
    let bundle = v7.coinbase.as_ref().expect("the coinbase bundle");
    assert_eq!(bundle.block_height, height(NU8_AT));
    assert_eq!(block.header.height, height(NU8_AT));
    let deposits: Vec<(u32, u64)> = bundle
        .lockbox_deposits
        .iter()
        .map(|(id, value)| (*id, u64::from(*value)))
        .collect();
    assert_eq!(deposits, [(0, DEFERRED), (1, FDLDF)]);
    assert_eq!(
        u64::from(bundle.block_subsidy),
        COINBASE_PAID + DEFERRED + FDLDF
    );
    let fees = 3 * FEE as i64;
    assert_eq!(v7.deltas.fee.as_i64(), fees);
    assert_eq!(v7.deltas.coinbase.as_i64(), COINBASE_PAID as i64 - fees);
    assert_eq!(v7.deltas.transparent.as_i64(), -(COINBASE_PAID as i64));

    // a coinbase without deposits has no deposit entries
    let later = blocks[NU8_AT as usize + 2].block.transactions()[0]
        .v7
        .as_ref()
        .and_then(|v7| v7.coinbase.as_ref())
        .expect("the coinbase bundle");
    assert!(later.lockbox_deposits.is_empty());
}

/// A PQ funding pays a PQ output at the index after its legacy outputs, and
/// the next block's PQ spend names it.
#[test]
fn a_pq_coin_is_funded_and_spent() {
    let blocks = across_nu8().into_blocks();
    let funded = &blocks[NU8_AT as usize];
    let funding = &funded.block.transactions()[2];
    assert_eq!(funding.transparent.inputs.len(), 1);
    assert!(funding.transparent.outputs.is_empty());
    assert_eq!(funding.transparent.pq_outputs.len(), 1);
    assert_eq!(funded.spendable.pq.len(), 2, "both coins are spendable");

    let spending = &blocks[NU8_AT as usize + 1];
    let spend = spending
        .block
        .transactions()
        .iter()
        .find(|tx| !tx.transparent.pq_inputs.is_empty())
        .expect("a PQ spend");
    let input = &spend.transparent.pq_inputs[0];
    assert_eq!((input.prev_txid, input.prev_index), (funding.txid, 0));
    assert!(spend.transparent.inputs.is_empty());
    assert_eq!(
        u64::from(spend.transparent.outputs[0].value) + FEE,
        u64::from(funding.transparent.pq_outputs[0].value)
    );
    assert_eq!(
        spend.v7.as_ref().expect("v7").fee_paid().map(u64::from),
        Ok(FEE)
    );
}

/// The ports render v7 transactions: the coinbase bundle and no `vin`, a PQ
/// output's number and parameter set, a PQ input's script, and the stated
/// fee at verbosity 3.
#[tokio::test]
async fn the_ports_render_v7_transactions() {
    let chain = across_nu8().build();
    let first = objects(&chain, NU8_AT).await;
    let coinbase = &first[0];
    assert_eq!(coinbase.version, 7);
    assert!(coinbase.inputs.is_empty());
    assert_eq!(coinbase.fee, None);
    let bundle = coinbase.coinbase.as_ref().expect("the coinbase bundle");
    assert_eq!(bundle.block_height, NU8_AT);
    assert_eq!(bundle.lockbox_deposits.len(), 2);
    assert_eq!(coinbase.value_pool_deltas.as_ref().map(Vec::len), Some(3));

    let funding = &first[2];
    assert_eq!(funding.fee.map(u64::from), Some(FEE));
    assert!(
        matches!(
            &funding.inputs[0],
            InputVerbose::Spend {
                prevout: Some(_),
                ..
            }
        ),
        "the legacy input's prevout is on the best chain"
    );
    let output = &funding.pq_outputs[0];
    assert_eq!((output.n, output.parameter_set.as_str()), (0, "bonsai"));

    let second = objects(&chain, NU8_AT + 1).await;
    let spend = second
        .iter()
        .find(|tx| !tx.pq_inputs.is_empty())
        .expect("a PQ spend");
    assert_eq!(spend.pq_inputs[0].txid, funding.txid);
    assert!(!spend.pq_inputs[0].script_sig.is_empty());
    assert_eq!(spend.fee.map(u64::from), Some(FEE));
    assert_eq!(second.last().map(|tx| tx.version), Some(6));

    // `getrawtransaction` answers the same object, less the prevouts and fee
    let answer = chain
        .get_transaction(funding.txid, TransactionVerbosity::Object)
        .await
        .expect("answered");
    let TransactionAnswer::Object(object) = answer else {
        panic!("an object was asked");
    };
    assert_eq!(object.pq_outputs, funding.pq_outputs);
    assert_eq!((object.fee, object.height), (None, Some(height(NU8_AT))));
}

/// From NU8 the pools count PQ coins as transparent value, report the
/// deferred lockbox and the FDLDF pool, and the value removed from
/// circulation; before it neither `fdldf` nor an NSM balance is reported.
#[tokio::test]
async fn the_pools_cross_nu8() {
    let chain = across_nu8().build();
    let before = chain
        .get_block_verbose(height(NU8_AT - 1), BlockVerbosity::TransactionIds)
        .await
        .expect("answered");
    assert!(before.value_pools.iter().all(|pool| pool.id != "fdldf"));
    assert_eq!(before.nsm_value_balance, None);

    let first = chain
        .get_block_verbose(height(NU8_AT), BlockVerbosity::TransactionIds)
        .await
        .expect("answered");
    let delta = |id: &str| {
        let pool = pool(&first.value_pools, id);
        pool.value_delta
            .expect("a block's pools carry deltas")
            .as_i64()
    };
    // three spends each lose their fee, two of them into PQ coins
    assert_eq!(delta("transparent"), COINBASE_PAID as i64 - 3 * FEE as i64);
    assert_eq!(delta("lockbox"), DEFERRED as i64);
    assert_eq!(delta("fdldf"), FDLDF as i64);
    let nsm = first.nsm_value_balance.as_ref().expect("reported from NU8");
    assert_eq!(
        (nsm.id.as_str(), u64::from(nsm.chain_value)),
        ("nsm", 3 * FEE)
    );
    assert_eq!(
        nsm.value_delta.map(|delta| delta.as_i64()),
        Some(3 * FEE as i64)
    );

    let info = chain.get_blockchain_info().await.expect("answered");
    let ids: Vec<&str> = info
        .value_pools
        .iter()
        .map(|pool| pool.id.as_str())
        .collect();
    assert_eq!(
        ids,
        [
            "transparent",
            "sprout",
            "sapling",
            "orchard",
            "lockbox",
            "ironwood",
            "fdldf"
        ]
    );
    assert_eq!(
        u64::from(pool(&info.value_pools, "lockbox").chain_value),
        DEFERRED
    );
    assert_eq!(
        u64::from(pool(&info.value_pools, "fdldf").chain_value),
        FDLDF
    );
    let nsm = info.nsm_value_balance.expect("reported from NU8");
    assert_eq!(
        u64::from(nsm.chain_value),
        5 * FEE,
        "five v7 spends paid fees"
    );
    let total: u64 = info
        .value_pools
        .iter()
        .map(|pool| u64::from(pool.chain_value))
        .sum();
    assert_eq!(u64::from(info.chain_supply.chain_value), total);
}

/// `getblockdeltas` faults on a block with PQ data rather than drop it.
#[tokio::test]
async fn block_deltas_fault_on_pq_data() {
    let chain = across_nu8().build();
    let blocks = across_nu8().into_blocks();
    let plain = chain
        .get_block_deltas(blocks[NU8_AT as usize - 1].hash())
        .await;
    assert!(plain.is_ok());
    let with_pq = chain.get_block_deltas(blocks[NU8_AT as usize].hash()).await;
    assert!(matches!(with_pq, Err(QueryError::NonDomain(_))));
}

/// Branches differing only in seed differ in their v7 coinbase.
#[test]
fn a_seed_tells_v7_branches_apart() {
    let tip = |seed| {
        let blocks = across_nu8()
            .block(BlockSpec::default().seeded(seed))
            .into_blocks();
        blocks.last().expect("a tip").hash()
    };
    assert_ne!(tip(1), tip(2));
}

/// A PQ output of an undefined format and scheme pair is refused by the
/// decoder with its own error.
#[test]
fn an_undefined_pq_pair_is_refused() {
    let bytes = crate::v7::undefined_pq_pair_transaction(NU8);
    assert!(matches!(
        zaino_encoding::parse_transaction(&bytes),
        Err(DecodeError::PqLock {
            format: 0,
            scheme: 2
        })
    ));
}

#[test]
#[should_panic(expected = "before NU8")]
fn pq_transactions_before_nu8_are_refused() {
    ChainBuilder::new().block(BlockSpec {
        pq_funds: 1,
        ..BlockSpec::default()
    });
}

#[test]
#[should_panic(expected = "before NU8")]
fn lockbox_deposits_before_nu8_are_refused() {
    ChainBuilder::new().block(BlockSpec {
        fdldf: 1,
        ..BlockSpec::default()
    });
}
