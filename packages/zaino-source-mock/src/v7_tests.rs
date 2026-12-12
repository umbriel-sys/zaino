//! A chain across NU8: v7 coinbases and spends, PQ funding and spending,
//! lockbox deposits, and what the ports answer for them.

use zaino_consensus::branch_id::NU8;
use zaino_encoding::raw::{RawTransaction, TxVersion};
use zaino_encoding::DecodeError;
use zaino_primitives::types::rpc::{
    InputVerbose, PqOutputDelta, SpentInfo, SpentOutpoint, TransactionVerbosity,
};
use zaino_primitives::types::{
    BlockTransactions, BlockVerbosity, CoinAddress, Height, InputList, Network, PqLookupAddress,
    PqOutput, ShieldedPool, TransparentLock, ValuePoolBalance,
};
use zaino_source::{
    OneShotGetAddressBalance as _, OneShotGetAddressDeltas as _, OneShotGetAddressTxids as _,
    OneShotGetAddressUtxos as _, OneShotGetBlockDeltas as _, OneShotGetBlockVerbose as _,
    OneShotGetBlockchainInfo as _, OneShotGetSpentInfo as _, OneShotGetTransaction as _,
    OneShotGetTxOut as _, QueryError, TransactionAnswer,
};

use crate::builder::FEE;
use crate::{
    Activations, BlockSpec, ChainBuilder, LockboxStreams, MockBlock, MockChain, NodeFacts, Upgrade,
};

/// NU8's first block.
const NU8_AT: u32 = 103;
/// The subsidy there: before the first halving, at NU7's spacing.
const SUBSIDY: u64 = 208_333_333;
/// The lockbox streams, as Mainnet's shares.
const STREAMS: LockboxStreams = LockboxStreams {
    deferred: 12,
    fdldf: 8,
};
const DEFERRED: u64 = 24_999_999;
const FDLDF: u64 = 16_666_666;
/// The part of `fees` removed from circulation.
const fn removed(fees: u64) -> u64 {
    fees * 6 / 10
}
/// What NU8's first coinbase pays: the subsidy the lockboxes leave and the
/// miner's share of three fees.
const COINBASE_PAID: u64 = SUBSIDY - DEFERRED - FDLDF + 3 * FEE - removed(3 * FEE);

fn height(h: u32) -> Height {
    Height::try_from(h).expect("a valid height")
}

/// Through NU7 from height 1 (NU6.1 onward from 2), NU8 from [`NU8_AT`]:
/// two blocks before it, then a block funding two PQ coins, a block
/// spending one PQ coin and funding another beside Ironwood notes, and an
/// empty block. Every coinbase from NU6 deposits into the deferred lockbox,
/// and from NU8 into the FDLDF lockbox ([`STREAMS`]).
fn across_nu8() -> ChainBuilder {
    let activations = Activations::through(Upgrade::Nu7, 1)
        .at(Upgrade::Nu8, NU8_AT)
        .with_lockbox_streams(STREAMS);
    ChainBuilder::with(NodeFacts::regtest(), activations)
        .matured()
        .blocks(2)
        .block(BlockSpec {
            spends: 1,
            pq_funds: 2,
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

/// The coinbase bundle states the height, the scheduled subsidy and the
/// funding streams' lockbox deposits; the block's fees are its fee delta,
/// six tenths of them leave circulation and the coinbase pays the rest.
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
    assert_eq!(u64::from(bundle.block_subsidy), SUBSIDY);
    let fees = 3 * FEE as i64;
    assert_eq!(v7.deltas.fee.as_i64(), fees);
    assert_eq!(v7.deltas.coinbase.as_i64(), COINBASE_PAID as i64 - fees);
    assert_eq!(v7.deltas.transparent.as_i64(), -(COINBASE_PAID as i64));
    let paid: u64 = block.transactions()[0]
        .transparent
        .outputs
        .iter()
        .map(|output| u64::from(output.value))
        .sum();
    assert_eq!(paid, COINBASE_PAID);

    // a network without an FDLDF stream deposits to the deferred lockbox only
    let plain = Activations::through(Upgrade::Nu7, 1).at(Upgrade::Nu8, 2);
    let blocks = ChainBuilder::with(NodeFacts::regtest(), plain)
        .blocks(2)
        .into_blocks();
    let bundle = blocks[2].block.transactions()[0]
        .v7
        .as_ref()
        .and_then(|v7| v7.coinbase.as_ref())
        .expect("the coinbase bundle");
    let deposits: Vec<(u32, u64)> = bundle
        .lockbox_deposits
        .iter()
        .map(|(id, value)| (*id, u64::from(*value)))
        .collect();
    assert_eq!(deposits, [(0, DEFERRED)]);
    assert_eq!(u64::from(bundle.block_subsidy), SUBSIDY);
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
/// deferred lockbox and the FDLDF pool; before it `fdldf` is listed empty.
/// The value removed from circulation is six tenths of every block's fees
/// from NU7, whatever the coinbase's version.
#[tokio::test]
async fn the_pools_cross_nu8() {
    let chain = across_nu8().build();
    let before = chain
        .get_block_verbose(height(NU8_AT - 1), BlockVerbosity::TransactionIds)
        .await
        .expect("answered");
    let fdldf = pool(&before.value_pools, "fdldf");
    assert_eq!((u64::from(fdldf.chain_value), fdldf.monitored), (0, false));
    // two v6 blocks each collected one fee
    let nsm = before.nsm_value_balance.as_ref().expect("reported");
    assert_eq!(
        (u64::from(nsm.chain_value), nsm.monitored),
        (2 * removed(FEE), true)
    );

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
    let nsm = first.nsm_value_balance.as_ref().expect("reported");
    assert_eq!(
        (nsm.id.as_str(), u64::from(nsm.chain_value)),
        ("nsm", 2 * removed(FEE) + removed(3 * FEE))
    );
    assert_eq!(
        nsm.value_delta.map(|delta| delta.as_i64()),
        Some(removed(3 * FEE) as i64)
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
        // NU6's one block at the post-Blossom subsidy, then NU7's
        75_000_000 + u64::from(NU8_AT + 1) * DEFERRED - crate::LOCKBOX_DISBURSEMENT,
        "every block from NU6, less NU6.1's disbursement"
    );
    assert_eq!(
        u64::from(pool(&info.value_pools, "fdldf").chain_value),
        3 * FDLDF
    );
    let nsm = info.nsm_value_balance.expect("reported");
    assert_eq!(
        u64::from(nsm.chain_value),
        2 * removed(FEE) + removed(3 * FEE) + removed(2 * FEE),
        "the fees of blocks 101 to 104"
    );
    let total: u64 = info
        .value_pools
        .iter()
        .map(|pool| u64::from(pool.chain_value))
        .sum();
    assert_eq!(u64::from(info.chain_supply.chain_value), total);
}

/// The lookup address of the PQ coin `tx` funds, and the coin.
fn funded(tx: &zaino_primitives::types::Transaction) -> (PqLookupAddress, PqOutput) {
    let coin = tx.transparent.pq_outputs[0];
    let address = PqLookupAddress::from_key(coin.lock.key(), Network::Regtest).expect("encodes");
    (address, coin)
}

/// The address ports hold PQ coins under their lookup addresses: a spent
/// coin is received and not held, an unspent one is a UTXO with its lock in
/// place of a script, and the deltas index a credit by its shared output
/// index and a debit by its place among the PQ inputs.
#[tokio::test]
async fn the_address_ports_hold_pq_coins() {
    let chain = across_nu8().build();
    let blocks = across_nu8().into_blocks();
    let first = &blocks[NU8_AT as usize].block;
    let second = &blocks[NU8_AT as usize + 1].block;
    // the first block funds two coins; the second spends the first of them
    let (spent_at, spent) = funded(&first.transactions()[2]);
    let (held_at, held) = funded(&first.transactions()[3]);
    let spender = second
        .transactions()
        .iter()
        .find(|tx| !tx.transparent.pq_inputs.is_empty())
        .expect("a PQ spend");
    let tip = height(NU8_AT + 2);
    let ask = |address: &PqLookupAddress| vec![address.as_str().to_owned()];

    let balance = chain.get_address_balance(ask(&spent_at)).await;
    let balance = balance.expect("answered");
    assert_eq!(u64::from(balance.balance), 0);
    assert_eq!(
        u128::from(balance.received),
        u128::from(u64::from(spent.value))
    );
    let balance = chain.get_address_balance(ask(&held_at)).await;
    assert_eq!(balance.expect("answered").balance, held.value);

    let utxos = |address: &PqLookupAddress| {
        chain.get_address_utxos(ask(address), zaino_source::UtxoPage::default())
    };
    assert!(utxos(&spent_at).await.expect("answered").is_empty());
    let unspent = utxos(&held_at).await.expect("answered");
    assert_eq!(unspent.len(), 1);
    assert_eq!(unspent[0].address, CoinAddress::Pq(held_at.clone()));
    assert_eq!(unspent[0].lock, TransparentLock::Pq(held.lock));
    assert_eq!(
        (unspent[0].output_index, unspent[0].satoshis),
        (0, held.value)
    );
    assert_eq!(unspent[0].txid, first.transactions()[3].txid);

    let txids = chain
        .get_address_txids(ask(&spent_at), height(0), tip)
        .await
        .expect("answered");
    assert_eq!(txids, [first.transactions()[2].txid, spender.txid]);

    let deltas = chain
        .get_address_deltas(ask(&spent_at), height(0), tip)
        .await
        .expect("answered");
    let seen: Vec<(i64, u32, u32)> = deltas
        .iter()
        .map(|delta| {
            (
                delta.satoshis.as_i64(),
                delta.index,
                u32::from(delta.height),
            )
        })
        .collect();
    let value = u64::from(spent.value) as i64;
    assert_eq!(seen, [(value, 0, NU8_AT), (-value, 0, NU8_AT + 1)]);
    assert!(deltas
        .iter()
        .all(|delta| delta.address == CoinAddress::Pq(spent_at.clone())));

    // an upper-case spelling names the same coins; another network's does not
    let shouted = vec![held_at.as_str().to_ascii_uppercase()];
    let balance = chain.get_address_balance(shouted).await.expect("answered");
    assert_eq!(balance.balance, held.value);
    let mainnet = PqLookupAddress::from_key(held.lock.key(), Network::Mainnet).expect("encodes");
    assert!(matches!(
        chain.get_address_balance(ask(&mainnet)).await,
        Err(QueryError::Domain(_))
    ));
}

/// A chain across NU8 keeps the source contract: its blocks, compact
/// blocks, transactions and chain info, the legacy address index, and the
/// PQ address index over a spent coin and a held one.
#[tokio::test]
async fn a_chain_across_nu8_keeps_the_contract() {
    use crate::contract;
    let chain = across_nu8().build();
    let blocks = across_nu8().into_blocks();
    let first = &blocks[NU8_AT as usize].block;
    let (spent, _) = funded(&first.transactions()[2]);
    let (held, _) = funded(&first.transactions()[3]);

    contract::blocks(&chain).await.expect("blocks");
    contract::compact_blocks(&chain)
        .await
        .expect("compact blocks");
    contract::transactions(&chain).await.expect("transactions");
    contract::tree_roots(&chain).await.expect("tree roots");
    contract::treestates(&chain).await.expect("treestates");
    contract::chain_info(&chain).await.expect("chain info");
    contract::issuance(&chain).await.expect("issuance");
    let miner = crate::address_of(&crate::MINER_SCRIPT, Network::Regtest).expect("P2PKH");
    let foreign = crate::address_of(&crate::MINER_SCRIPT, Network::Mainnet).expect("P2PKH");
    contract::address_index(&chain, &miner, &foreign)
        .await
        .expect("address index");
    contract::pq_address_index(&chain, spent.as_str(), held.as_str())
        .await
        .expect("PQ address index");
    // the two addresses swapped break it
    assert!(
        contract::pq_address_index(&chain, held.as_str(), spent.as_str())
            .await
            .is_err()
    );
}

/// A spent PQ coin's spender is a PQ input, named by its list; `gettxout`
/// answers nothing for a PQ coin, spent or not.
#[tokio::test]
async fn spent_info_names_the_pq_input_list() {
    let chain = across_nu8().build();
    let blocks = across_nu8().into_blocks();
    let first = &blocks[NU8_AT as usize].block;
    let funding = &first.transactions()[2];
    let spender = blocks[NU8_AT as usize + 1]
        .block
        .transactions()
        .iter()
        .find(|tx| !tx.transparent.pq_inputs.is_empty())
        .expect("a PQ spend")
        .txid;
    let outpoint = |tx: &zaino_primitives::types::Transaction| SpentOutpoint {
        txid: tx.txid,
        index: 0,
    };
    let info = chain.get_spent_info(outpoint(funding)).await;
    assert_eq!(
        info.expect("spent"),
        SpentInfo {
            txid: spender,
            index: 0,
            input_list: InputList::Pq,
            height: height(NU8_AT + 1),
        }
    );
    // the legacy output the funding spent was spent by a legacy input
    let legacy = &funding.transparent.inputs[0];
    let info = chain
        .get_spent_info(SpentOutpoint {
            txid: legacy.prev_txid,
            index: legacy.prev_index,
        })
        .await
        .expect("spent");
    assert_eq!(
        (info.txid, info.input_list),
        (funding.txid, InputList::Legacy)
    );
    assert!(matches!(
        chain
            .get_spent_info(outpoint(&first.transactions()[3]))
            .await,
        Err(QueryError::Domain(_))
    ));
    for tx in [funding, &first.transactions()[3]] {
        let out = chain.get_tx_out(tx.txid, 0, true).await.expect("answered");
        assert_eq!(out, None, "gettxout is null for a PQ output");
    }
}

/// `getblockdeltas` lists PQ outputs and inputs beside the legacy ones,
/// under their lookup addresses.
#[tokio::test]
async fn block_deltas_list_pq_inputs_and_outputs() {
    let chain = across_nu8().build();
    let blocks = across_nu8().into_blocks();
    let first = &blocks[NU8_AT as usize];
    let (address, coin) = funded(&first.block.transactions()[2]);
    let deltas = chain
        .get_block_deltas(first.hash())
        .await
        .expect("answered");
    let funding = &deltas.deltas[2];
    assert_eq!(funding.inputs.len(), 1);
    assert!(funding.outputs.is_empty() && funding.pq_inputs.is_empty());
    assert_eq!(
        funding.pq_outputs,
        [PqOutputDelta {
            address: address.clone(),
            satoshis: coin.value,
            index: 0,
        }]
    );

    let second = &blocks[NU8_AT as usize + 1];
    let deltas = chain
        .get_block_deltas(second.hash())
        .await
        .expect("answered");
    let spend = deltas
        .deltas
        .iter()
        .find(|delta| !delta.pq_inputs.is_empty())
        .expect("a PQ spend");
    let input = &spend.pq_inputs[0];
    assert_eq!(input.address, address);
    assert_eq!(input.satoshis.as_i64(), -(u64::from(coin.value) as i64));
    assert_eq!((input.index, input.prev_output), (0, 0));
    assert_eq!(input.prev_txid, first.block.transactions()[2].txid);
    assert_eq!(spend.outputs.len(), 1);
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

/// A fetched block holding such a transaction is refused by the JSON-RPC
/// adapter's block parse with the decoder's own error: never a block with
/// the output dropped or misread.
#[test]
fn a_block_with_an_undefined_pq_pair_is_refused() {
    use zaino_source_zcash_rpc::{parse_block, BlockVerification, RawBlockError};
    let blocks = across_nu8().into_blocks();
    let raw = blocks[NU8_AT as usize].raw.as_ref().expect("bytes");
    // the block's header and coinbase, then the undefined transaction
    let mut bytes = raw.header.clone();
    bytes.push(2);
    bytes.extend(&raw.transactions[0]);
    bytes.extend(crate::v7::undefined_pq_pair_transaction(NU8));
    for level in [BlockVerification::Off, BlockVerification::Light] {
        assert!(matches!(
            parse_block(&bytes, level),
            Err(RawBlockError::Decode(DecodeError::PqLock {
                format: 0,
                scheme: 2
            }))
        ));
    }
}

/// `getrawtransaction`'s object for every transaction across NU8 is the one
/// zebrad's own builder writes: v7 coinbases, PQ funding and PQ spends.
#[tokio::test]
async fn v7_objects_are_zebrads() {
    let chain = across_nu8().build();
    let mut v7 = 0;
    for at in [NU8_AT, NU8_AT + 1, NU8_AT + 2] {
        for listed in objects(&chain, at).await {
            let answer = chain
                .get_transaction(listed.txid, TransactionVerbosity::Object)
                .await
                .expect("answered");
            let TransactionAnswer::Object(object) = answer else {
                panic!("an object was asked");
            };
            let zebrad = chain
                .zebrad_transaction(listed.txid)
                .expect("zebra reads it");
            let zebrad = zaino_source_zcash_rpc::parse_transaction_object(&zebrad)
                .unwrap_or_else(|error| panic!("height {at}: {error}"));
            assert_eq!(*object, zebrad, "height {at}");
            v7 += usize::from(object.version == 7);
        }
    }
    assert!(v7 >= 5, "{v7} v7 objects compared");
}

/// Every block across NU8, re-parsed at `Full`, is the block built: zebra's
/// parse agrees with ours on v7 coinbases, PQ funding and PQ spends.
#[test]
fn every_block_across_nu8_passes_full_verification() {
    use zaino_source_zcash_rpc::{parse_block, BlockVerification};
    let blocks = across_nu8().into_blocks();
    let mut v7 = 0;
    for built in &blocks {
        let raw = built.raw.as_ref().expect("built with bytes");
        let full = parse_block(&raw.block, BlockVerification::Full)
            .unwrap_or_else(|error| panic!("height {}: {error}", built.height()));
        assert_eq!(full, built.block, "height {}", built.height());
        v7 += full
            .transactions()
            .iter()
            .filter(|transaction| transaction.v7.is_some())
            .count();
    }
    assert!(v7 >= 5, "{v7} v7 transactions compared");
}

#[test]
#[should_panic(expected = "before NU8")]
fn pq_transactions_before_nu8_are_refused() {
    ChainBuilder::new().block(BlockSpec {
        pq_funds: 1,
        ..BlockSpec::default()
    });
}
