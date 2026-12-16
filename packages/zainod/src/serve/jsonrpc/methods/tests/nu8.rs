//! The methods over a chain past NU8: v7 transactions and PQ transparent
//! coins (ZIP 248, ZIP 273), from Zaino's own indexes.

use std::sync::OnceLock;

use zaino_primitives::types::{Height, PqLookupAddress, Transaction};
use zaino_source::{
    OneShotGetAddressBalance as _, OneShotGetAddressDeltas as _, OneShotGetAddressTxids as _,
    OneShotGetAddressUtxos as _, UtxoPage,
};
use zaino_source_mock::{Activations, BlockSpec, ChainBuilder, LockboxStreams, Upgrade};

use super::*;

const NU8_AT: u32 = 121;
const NU8_TIP: u32 = 140;

fn activations() -> Activations {
    Activations::through(Upgrade::Nu7, 1)
        .at(Upgrade::Nu8, NU8_AT)
        .with_lockbox_streams(LockboxStreams {
            deferred: 12,
            fdldf: 8,
        })
}

/// From NU8 every block spends a legacy output, funds two PQ coins and
/// spends one the block before it funded.
fn nu8_chain() -> MockChain {
    static BLOCKS: OnceLock<Vec<MockBlock>> = OnceLock::new();
    let blocks = BLOCKS.get_or_init(|| {
        let before = ChainBuilder::with(NodeFacts::regtest(), activations())
            .matured()
            .blocks(NU8_AT - 101);
        (NU8_AT..=NU8_TIP)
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

/// The lookup address of the PQ coin `tx` funds.
fn funded(tx: &Transaction) -> PqLookupAddress {
    let coin = tx.transparent.pq_outputs[0];
    PqLookupAddress::from_key(coin.lock.key(), Network::Regtest).expect("encodes")
}

/// The transactions of the block at `height` that fund a PQ coin.
fn funding(chain: &MockChain, height: u32) -> Vec<Transaction> {
    let block = block(chain, height);
    let funds = |tx: &&Transaction| !tx.transparent.pq_outputs.is_empty();
    block
        .block
        .transactions()
        .iter()
        .filter(funds)
        .cloned()
        .collect()
}

/// A PQ lookup address goes through every address method, in either case,
/// and answers what the validator's own ports answer for it: a spent coin's
/// credit and debit, a held coin as a UTXO without a script. A lookup
/// address for another network is refused as any foreign address.
#[tokio::test]
async fn jsonrpc_a_pq_address_round_trips_through_every_address_method() {
    let chain = nu8_chain();
    let rpc = local(&chain).await;
    let tip = Height::try_from(NU8_TIP).expect("small");
    // NU8's first block funds two coins and the next block spends one
    let spent_by_next = funding(&chain, NU8_AT);
    let held_at_tip = funding(&chain, NU8_TIP);
    let addresses = spent_by_next.iter().chain(&held_at_tip).map(funded);
    let mut spent = 0;
    for address in addresses {
        let asked = vec![address.as_str().to_owned()];
        let balance = chain
            .get_address_balance(asked.clone())
            .await
            .expect("answered");
        let utxos = chain
            .get_address_utxos(asked.clone(), UtxoPage::default())
            .await
            .expect("answered");
        let txids = chain
            .get_address_txids(asked.clone(), Height::GENESIS, tip)
            .await
            .expect("answered");
        let deltas = chain
            .get_address_deltas(asked, Height::GENESIS, tip)
            .await
            .expect("answered");
        spent += usize::from(utxos.is_empty());

        // the canonical spelling and its upper-case form are one address
        for spelling in [address.as_str().to_owned(), address.as_str().to_uppercase()] {
            let request = json!([{ "addresses": [spelling] }]);
            assert_eq!(
                ok(&rpc, "getaddressbalance", request.clone()).await,
                json!({
                    "balance": u64::from(balance.balance),
                    "received": u64::try_from(u128::from(balance.received)).expect("small"),
                })
            );
            let served = ok(&rpc, "getaddressutxos", request.clone()).await;
            let expected: Vec<Value> = utxos
                .iter()
                .map(|utxo| {
                    json!({
                        "address": address.as_str(),
                        "txid": display_hex(utxo.txid.into()),
                        "outputIndex": utxo.output_index,
                        "script": "",
                        "satoshis": u64::from(utxo.satoshis),
                        "height": u32::from(utxo.height),
                    })
                })
                .collect();
            assert_eq!(served, json!(expected));
            let listed: Vec<String> = txids
                .iter()
                .map(|txid| display_hex((*txid).into()))
                .collect();
            assert_eq!(
                ok(&rpc, "getaddresstxids", request.clone()).await,
                json!(listed)
            );
            let expected: Vec<Value> = deltas
                .iter()
                .map(|delta| {
                    json!({
                        "satoshis": delta.satoshis.as_i64(),
                        "txid": display_hex(delta.txid.into()),
                        "index": delta.index,
                        "height": u32::from(delta.height),
                        "address": address.as_str(),
                        "blockindex": delta.block_index.expect("the mock states it"),
                    })
                })
                .collect();
            assert_eq!(ok(&rpc, "getaddressdeltas", request).await, json!(expected));
        }
    }
    assert!(spent >= 1, "one of NU8's first coins is spent");

    // mixed with a legacy address: the legacy answer plus the PQ one
    let held = funded(&held_at_tip[0]);
    let miner = address(&MINER_SCRIPT);
    let sum = |a: &Value, b: &Value| a["balance"].as_u64().zip(b["balance"].as_u64());
    let legacy = ok(&rpc, "getaddressbalance", json!([miner])).await;
    let pq = ok(&rpc, "getaddressbalance", json!([held.as_str()])).await;
    let both = ok(
        &rpc,
        "getaddressbalance",
        json!([{ "addresses": [miner, held.as_str()] }]),
    )
    .await;
    assert_eq!(
        both["balance"].as_u64(),
        sum(&legacy, &pq).map(|(a, b)| a + b)
    );

    // another network's lookup address, and a `tu` string that is none
    let key = held_at_tip[0].transparent.pq_outputs[0].lock.key();
    let mainnet = PqLookupAddress::from_key(key, Network::Mainnet).expect("encodes");
    let mut broken = held.as_str().to_owned();
    broken.pop();
    for method in [
        "getaddressbalance",
        "getaddressutxos",
        "getaddresstxids",
        "getaddressdeltas",
    ] {
        // refused as a legacy address for another network is, and as a
        // malformed one is
        for (refused, code) in [
            (mainnet.as_str(), INVALID_PARAMETER),
            (broken.as_str(), INVALID_ADDRESS_OR_KEY),
        ] {
            assert_eq!(
                call(&rpc, method, json!([{ "addresses": [refused] }])).await,
                Err(code),
                "{method} {refused}"
            );
        }
    }

    // as Zakura: unified and valid to `z_validateaddress`, echoed as sent;
    // not a transparent address to `validateaddress`
    let upper = held.as_str().to_uppercase();
    for spelling in [held.as_str(), upper.as_str()] {
        assert_eq!(
            ok(&rpc, "z_validateaddress", json!([spelling])).await,
            json!({
                "isvalid": true, "address": spelling, "address_type": "unified", "ismine": false,
            })
        );
        assert_eq!(
            ok(&rpc, "validateaddress", json!([spelling])).await,
            json!({ "isvalid": false })
        );
    }
    assert_eq!(
        ok(&rpc, "z_validateaddress", json!([mainnet.as_str()])).await,
        json!({ "isvalid": false })
    );
}

/// A v7 block is served with its v7 and PQ fields: the coinbase bundle and
/// value pool deltas, `pqvin` and `pqvout`, the PQ lists of `getblockdeltas`,
/// a PQ spender named by its input list, and PQ coins in the output set. A
/// block before NU8 has none of the new fields.
#[tokio::test]
async fn jsonrpc_a_v7_block_is_served_with_its_pq_data() {
    let chain = nu8_chain();
    let rpc = local(&chain).await;

    let at = NU8_AT + 1;
    let verbose = ok(&rpc, "getblock", json!([at.to_string(), 2])).await;
    let coinbase = &verbose["tx"][0];
    assert_eq!(coinbase["version"], json!(7));
    assert_eq!(coinbase["vin"], json!([]));
    assert_eq!(coinbase["coinbase"]["blockHeight"], json!(at));
    assert_eq!(
        coinbase["coinbase"]["blockSubsidyZat"],
        json!(208_333_333u64)
    );
    assert_eq!(
        coinbase["coinbase"]["lockboxDeposits"],
        json!([
            { "lockboxId": 0, "value": 0.24999999, "valueZat": 24_999_999 },
            { "lockboxId": 1, "value": 0.16666666, "valueZat": 16_666_666 },
        ])
    );
    let transactions = verbose["tx"].as_array().expect("transactions");
    assert!(transactions
        .iter()
        .all(|tx| tx["valuePoolDeltas"].is_array()));
    let funds = transactions
        .iter()
        .find(|tx| tx.get("pqvout").is_some())
        .expect("a PQ funding");
    let block_txs = block(&chain, at);
    let funded_here = funding(&chain, at);
    let funded_before = funding(&chain, NU8_AT);
    let held_at_tip = funding(&chain, NU8_TIP);
    let coin = funded_here[0].transparent.pq_outputs[0];
    assert_eq!(
        funds["pqvout"],
        json!([{
            "value": u64::from(coin.value) as f64 / 1e8,
            "valueZat": u64::from(coin.value),
            "n": funded_here[0].transparent.outputs.len(),
            "parameterSet": "bonsai",
            "format": 0,
            "scheme": 1,
            "commitment": hex::encode(coin.lock.commitment),
        }])
    );
    let spends = transactions
        .iter()
        .find(|tx| tx.get("pqvin").is_some())
        .expect("a PQ spend");
    let spender = block_txs
        .block
        .transactions()
        .iter()
        .find(|tx| !tx.transparent.pq_inputs.is_empty())
        .expect("a PQ spend");
    let input = &spender.transparent.pq_inputs[0];
    assert_eq!(
        spends["pqvin"][0]["txid"],
        json!(display_hex(input.prev_txid.into()))
    );
    assert_eq!(spends["pqvin"][0]["vout"], json!(input.prev_index));
    assert!(spends["pqvin"][0]["scriptSig"].get("asm").is_none());

    // before NU8: none of the new fields
    let before = ok(&rpc, "getblock", json!([(NU8_AT - 1).to_string(), 2])).await;
    for tx in before["tx"].as_array().expect("transactions") {
        for field in ["pqvin", "pqvout", "valuePoolDeltas", "coinbase"] {
            assert!(tx.get(field).is_none(), "{field}");
        }
    }

    // getblockdeltas: the PQ lists under the canonical lookup address
    let deltas = ok(&rpc, "getblockdeltas", json!([hash(&chain, at)])).await;
    let deltas = deltas["deltas"].as_array().expect("deltas");
    let spent_coin = funded(
        funded_before
            .iter()
            .find(|tx| tx.txid == input.prev_txid)
            .expect("funded by the block before"),
    );
    let debit = deltas
        .iter()
        .find(|delta| delta.get("pqinputs").is_some())
        .expect("a PQ input delta");
    assert_eq!(debit["pqinputs"][0]["address"], json!(spent_coin.as_str()));
    assert_eq!(debit["pqinputs"][0]["index"], json!(0));
    assert_eq!(debit["pqinputs"][0]["prevout"], json!(input.prev_index));
    let credit = deltas
        .iter()
        .find(|delta| delta.get("pqoutputs").is_some())
        .expect("a PQ output delta");
    assert_eq!(
        credit["pqoutputs"][0]["address"],
        json!(funded(&funded_here[0]).as_str())
    );
    let plain = ok(&rpc, "getblockdeltas", json!([hash(&chain, NU8_AT - 1)])).await;
    for delta in plain["deltas"].as_array().expect("deltas") {
        assert!(delta.get("pqinputs").is_none() && delta.get("pqoutputs").is_none());
    }

    // getspentinfo: the PQ spender by its place in `pqvin`
    let outpoint = json!({
        "txid": display_hex(input.prev_txid.into()),
        "index": input.prev_index,
    });
    assert_eq!(
        ok(&rpc, "getspentinfo", json!([outpoint])).await,
        json!({
            "txid": display_hex(spender.txid.into()),
            "index": 0,
            "inputList": "pqvin",
            "height": at,
        })
    );
    // gettxout answers nothing for a PQ coin, spent or not
    let held = &held_at_tip[0];
    let held_index = held.transparent.outputs.len();
    assert_eq!(
        ok(
            &rpc,
            "gettxout",
            json!([display_hex(held.txid.into()), held_index])
        )
        .await,
        Value::Null
    );

    // gettxoutsetinfo counts PQ coins (D13): every coin above genesis that
    // no input spent, legacy and PQ
    let mut unspent = HashSet::new();
    let mut total = 0u64;
    let mut values = std::collections::HashMap::new();
    for height in 1..=NU8_TIP {
        for tx in block(&chain, height).block.transactions() {
            for (index, coin) in tx.transparent.coins() {
                unspent.insert((tx.txid, index));
                values.insert((tx.txid, index), u64::from(coin.value()));
                total += u64::from(coin.value());
            }
            let inputs = tx.transparent.inputs.iter();
            for input in inputs.chain(&tx.transparent.pq_inputs) {
                if unspent.remove(&(input.prev_txid, input.prev_index)) {
                    total -= values[&(input.prev_txid, input.prev_index)];
                }
            }
        }
    }
    let pq_unspent = (NU8_AT..=NU8_TIP).count();
    assert!(pq_unspent > 0);
    let set = ok(&rpc, "gettxoutsetinfo", json!([])).await;
    assert_eq!(set["height"], json!(NU8_TIP));
    assert_eq!(set["txouts"], json!(unspent.len()));
    assert_eq!(set["total_amount"], json!(total as f64 / 1e8));
}
