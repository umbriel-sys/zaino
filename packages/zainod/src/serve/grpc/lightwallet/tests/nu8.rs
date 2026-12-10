//! The light-wallet requests over a chain past NU8: PQ transparent coins in
//! compact blocks, the mempool and the address methods (the protocol draft
//! of lightwallet-protocol pull request 39).

use std::sync::OnceLock;

use zaino_primitives::types::{Height, PqLookupAddress, Transaction, TransparentLock};
use zaino_proto::proto::compact_formats::CompactTx;
use zaino_source::{OneShotGetAddressBalance as _, OneShotGetAddressUtxos as _, UtxoPage};
use zaino_source_mock::{Activations, BlockSpec, ChainBuilder, MockBlock, Upgrade};

use super::*;

/// NU8's first block; the validator serves ten past it.
const NU8_AT: u32 = SERVED - 10;

fn activations() -> Activations {
    Activations::through(Upgrade::Nu7, 1).at(Upgrade::Nu8, NU8_AT)
}

/// From NU8 every block spends a legacy output, funds two PQ coins and
/// spends one the block before it funded.
fn nu8_chain() -> MockChain {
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
    let chain = MockChain::new(facts, blocks.clone());
    chain.serve_to(SERVED);
    chain
}

fn transactions(chain: &MockChain, height: u32) -> Vec<Transaction> {
    let block = chain.block_at(height).expect("served");
    block.block.transactions().to_vec()
}

fn has_pq(tx: &Transaction) -> bool {
    !(tx.transparent.pq_inputs.is_empty() && tx.transparent.pq_outputs.is_empty())
}

fn pools(pools: &[PoolType]) -> Vec<i32> {
    pools.iter().map(|pool| *pool as i32).collect()
}

/// The PQ lists a compact transaction carries are its transaction's own.
fn assert_pq_lists(compact: &CompactTx, tx: &Transaction) {
    let inputs: Vec<_> = compact
        .pq_vin
        .iter()
        .map(|input| (input.prevout_txid.clone(), input.prevout_index))
        .collect();
    let expected: Vec<_> = tx
        .transparent
        .pq_inputs
        .iter()
        .map(|input| (<[u8; 32]>::from(input.prev_txid).to_vec(), input.prev_index))
        .collect();
    assert_eq!(inputs, expected);
    let first_pq = u32::try_from(tx.transparent.outputs.len()).expect("small");
    let outputs: Vec<_> = compact
        .pq_vout
        .iter()
        .map(|out| {
            (
                out.value,
                out.format,
                out.scheme,
                out.commitment.clone(),
                out.index,
            )
        })
        .collect();
    let expected: Vec<_> = (first_pq..)
        .zip(&tx.transparent.pq_outputs)
        .map(|(index, out)| {
            (
                u64::from(out.value),
                u32::from(out.lock.format),
                u32::from(out.lock.scheme),
                out.lock.commitment.to_vec(),
                index,
            )
        })
        .collect();
    assert_eq!(outputs, expected);
}

/// `GetLightdInfo` states PQ support; `GetBlock` always carries the PQ
/// lists; a range carries them only when `PQ_TRANSPARENT` is named, which
/// selects nothing else and which `TRANSPARENT` does not imply; a nullifier
/// range ignores it. A client naming no PQ pool sees no PQ field.
#[tokio::test]
async fn compact_blocks_carry_pq_lists_when_named() {
    let chain = nu8_chain();
    let rpc = lightwallet_with_a_store(&chain).await;
    let info = rpc
        .get_lightd_info(request(Empty {}))
        .await
        .expect("answered")
        .into_inner();
    assert!(info.pq_transparent_support && info.pq_compact_support);
    assert_eq!(info.lightwallet_protocol_version, "v0.7.0-pq.1");

    let height = NU8_AT + 1;
    let block = transactions(&chain, height);
    assert!(block.iter().filter(|tx| has_pq(tx)).count() >= 2);
    let whole = rpc
        .get_block(request(at(height)))
        .await
        .expect("answered")
        .into_inner();
    assert_eq!(whole.vtx.len(), block.len());
    for (compact, tx) in whole.vtx.iter().zip(&block) {
        assert_pq_lists(compact, tx);
    }

    let ranged = |pool_types: Vec<i32>| {
        let rpc = rpc.clone();
        async move {
            let stream = rpc
                .get_block_range(request(BlockRange {
                    start: Some(at(NU8_AT - 1)),
                    end: Some(at(SERVED)),
                    pool_types,
                }))
                .await
                .expect("opens")
                .into_inner();
            let blocks: Vec<_> = stream.map(|block| block.expect("served")).collect().await;
            assert_eq!(blocks.len(), (NU8_AT - 1..=SERVED).count());
            blocks
        }
    };
    let no_pq = |tx: &CompactTx| tx.pq_vin.is_empty() && tx.pq_vout.is_empty();
    // the default pools, and transparent alone: no PQ field
    for named in [Vec::new(), pools(&[PoolType::Transparent])] {
        let blocks = ranged(named).await;
        assert!(blocks.iter().flat_map(|block| &block.vtx).all(no_pq));
    }
    // PQ transparent alone: the PQ transactions, with nothing but PQ data
    let blocks = ranged(pools(&[PoolType::PqTransparent])).await;
    for (served, at) in blocks.iter().zip(NU8_AT - 1..) {
        let chain_txs = transactions(&chain, at);
        let expected: Vec<_> = chain_txs
            .iter()
            .enumerate()
            .filter(|(_, tx)| has_pq(tx))
            .collect();
        assert_eq!(served.vtx.len(), expected.len(), "{at}");
        for (compact, (index, tx)) in served.vtx.iter().zip(expected) {
            assert_eq!(compact.index, index as u64);
            assert!(compact.vin.is_empty() && compact.vout.is_empty());
            assert!(compact.spends.is_empty() && compact.actions.is_empty());
            assert_pq_lists(compact, tx);
        }
    }
    // both transparent pools: each transaction's legacy and PQ lists
    let blocks = ranged(pools(&[PoolType::Transparent, PoolType::PqTransparent])).await;
    let funding = blocks
        .iter()
        .flat_map(|block| &block.vtx)
        .find(|tx| !tx.pq_vout.is_empty())
        .expect("a PQ funding");
    assert!(!funding.vin.is_empty(), "funded from a legacy output");

    let nullifiers = rpc
        .get_block_range_nullifiers(request(BlockRange {
            start: Some(at(NU8_AT)),
            end: Some(at(SERVED)),
            pool_types: pools(&[PoolType::PqTransparent]),
        }))
        .await
        .expect("opens")
        .into_inner()
        .map(|block| block.expect("served"))
        .collect::<Vec<_>>()
        .await;
    assert!(nullifiers.iter().flat_map(|block| &block.vtx).all(no_pq));
}

/// `GetMempoolTx` serves a pending PQ transaction's lists when
/// `PQ_TRANSPARENT` is named, and drops it otherwise.
#[tokio::test]
async fn mempool_transactions_carry_pq_lists_when_named() {
    let chain = nu8_chain();
    let rpc = lightwallet(&chain).await;
    let pending: Vec<Transaction> = transactions(&chain, SERVED + 1)
        .into_iter()
        .skip(1)
        .collect();
    assert!(pending.iter().any(has_pq));
    let listed = |pool_types: Vec<i32>| {
        let rpc = rpc.clone();
        async move {
            let stream = rpc
                .get_mempool_tx(request(GetMempoolTxRequest {
                    exclude_txid_suffixes: Vec::new(),
                    pool_types,
                }))
                .await
                .expect("opens")
                .into_inner();
            let served: Vec<_> = stream.map(|tx| tx.expect("served")).collect().await;
            served
        }
    };
    assert!(
        listed(Vec::new()).await.is_empty(),
        "nothing in the shielded pools"
    );
    let served = listed(pools(&[PoolType::PqTransparent])).await;
    assert_eq!(served.len(), pending.iter().filter(|tx| has_pq(tx)).count());
    for compact in &served {
        let tx = pending
            .iter()
            .find(|tx| <[u8; 32]>::from(tx.txid).as_slice() == compact.txid.as_slice())
            .expect("a pending transaction");
        assert_pq_lists(compact, tx);
        assert!(compact.vin.is_empty() && compact.vout.is_empty());
    }
}

/// The transparent address methods take a PQ lookup address: its balance
/// and transactions are the validator's, and its UTXO is a PQ coin under
/// the canonical address, with `pq` set and no script.
#[tokio::test]
async fn pq_lookup_addresses_go_through_the_address_methods() {
    let chain = nu8_chain();
    let rpc = lightwallet_with_a_store(&chain).await;
    // funded at the served tip, so unspent
    let held = transactions(&chain, SERVED)
        .into_iter()
        .find(|tx| !tx.transparent.pq_outputs.is_empty())
        .expect("a PQ funding");
    let coin = held.transparent.pq_outputs[0];
    let address = PqLookupAddress::from_key(coin.lock.key(), Network::Regtest).expect("encodes");
    let asked = vec![address.as_str().to_owned()];
    let expected = chain
        .get_address_utxos(asked.clone(), UtxoPage::default())
        .await
        .expect("answered");
    let [utxo] = expected.as_slice() else {
        panic!("one held coin, found {}", expected.len());
    };
    assert!(matches!(utxo.lock, TransparentLock::Pq(_)));
    let balance = chain.get_address_balance(asked).await.expect("answered");

    for spelling in [address.as_str().to_owned(), address.as_str().to_uppercase()] {
        let served = rpc
            .get_taddress_balance(request(AddressList {
                addresses: vec![spelling.clone()],
            }))
            .await
            .expect("answered")
            .into_inner();
        assert_eq!(
            served.value_zat,
            i64::try_from(u64::from(balance.balance)).expect("small")
        );

        let utxos = rpc
            .get_address_utxos(request(GetAddressUtxosArg {
                addresses: vec![spelling.clone()],
                start_height: 0,
                max_entries: 0,
            }))
            .await
            .expect("answered")
            .into_inner()
            .address_utxos;
        let [served] = utxos.as_slice() else {
            panic!("one held coin, served {}", utxos.len());
        };
        assert_eq!(served.address, address.as_str());
        assert!(served.script.is_empty());
        let pq = served.pq.as_ref().expect("a PQ coin");
        assert_eq!(
            (pq.format, pq.scheme, pq.commitment.as_slice()),
            (0, 1, coin.lock.commitment.as_slice())
        );
        assert_eq!(served.txid, <[u8; 32]>::from(held.txid).to_vec());
        assert_eq!(
            u32::try_from(served.index).expect("small"),
            u32::try_from(held.transparent.outputs.len()).expect("small")
        );
        assert_eq!(
            served.value_zat,
            i64::try_from(u64::from(coin.value)).expect("small")
        );
        assert_eq!(served.height, u64::from(SERVED));

        let txids = rpc
            .get_taddress_txids(request(TransparentAddressBlockFilter {
                address: spelling,
                range: Some(range(NU8_AT, SERVED)),
            }))
            .await
            .expect("opens")
            .into_inner()
            .map(|tx| tx.expect("served"))
            .collect::<Vec<_>>()
            .await;
        let [funding] = txids.as_slice() else {
            panic!("one transaction, served {}", txids.len());
        };
        assert_eq!(funding.height, u64::from(SERVED));
    }

    // a legacy coin's reply has no `pq`
    let legacy = rpc
        .get_address_utxos(request(GetAddressUtxosArg {
            addresses: vec![miner()],
            start_height: u64::from(u32::from(Height::try_from(NU8_AT).expect("small"))),
            max_entries: 1,
        }))
        .await
        .expect("answered")
        .into_inner()
        .address_utxos;
    assert!(matches!(legacy.as_slice(), [utxo] if utxo.pq.is_none() && !utxo.script.is_empty()));
}
