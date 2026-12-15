//! Zaino over a Zakura regtest that crosses NU8: v7 coinbases, a PQ coin
//! funded and spent here, and every answer compared with the node's own.

use std::time::Duration;

use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use zaino_encoding::{render_transaction, Placement};
use zaino_primitives::types::{BlockConfirmations, BlockHash, Height, Network};
use zaino_proto::proto::service::{GetMempoolTxRequest, PoolType};
use zaino_source_zcash_rpc::parse_transaction_object;
use zaino_testutils::zakurad::{op_true_address, regtest_heights, DEFERRED_SHARE, FDLDF_SHARE};
use zaino_testutils::{
    assert_rpc_parity, chain_state, process, IndexerConfig, JsonRpcClient, Validator as _, Zainod,
    Zakurad, ZakuradConfig, ORCHARD_MINER_ADDRESS, SAPLING_MINER_ADDRESS,
};
use zakura::{Built, Coin, PqSigner};

/// NU8's first block.
const NU8: u32 = 106;
/// The cached chain's tip: below NU8, with its first coinbases mature.
const BASE: u32 = 104;
const READY: Duration = Duration::from_secs(180);
/// What a funding locks to the PQ key.
const PQ_VALUE: u64 = 50_000_000;

/// The coinbase output of the block at `height`: an `OP_TRUE` coin.
async fn coinbase_coin(node: &JsonRpcClient, height: u32) -> Result<Coin> {
    let block = node
        .call_value("getblock", json!([height.to_string(), 2]))
        .await?;
    let coinbase = &block["tx"][0];
    let txid = hex::decode(coinbase["txid"].as_str().context("txid")?)?;
    let mut wire = [0u8; 32];
    ensure!(txid.len() == 32, "a txid is 32 bytes");
    wire.copy_from_slice(&txid);
    wire.reverse();
    Ok(Coin {
        txid: wire,
        index: 0,
        value: coinbase["vout"][0]["valueZat"]
            .as_u64()
            .context("valueZat")?,
    })
}

/// Waits until the indexer's mempool holds `txid`.
async fn in_mempool(zaino: &JsonRpcClient, txid: &str) -> Result<()> {
    process::poll(
        "the indexer's mempool holding the transaction",
        Duration::from_millis(100),
        READY,
        || async {
            let listed = zaino.call_value("getrawmempool", json!([])).await.ok()?;
            let held = listed.as_array()?.iter().any(|held| held == txid);
            held.then_some(())
        },
    )
    .await
}

/// The node's and the indexer's answers agree for `address` on the three
/// address methods both serve.
async fn address_parity(node: &JsonRpcClient, zaino: &JsonRpcClient, address: &str) -> Result<()> {
    let addresses = format!("[{{\"addresses\": [\"{address}\"]}}]");
    let ranged = format!("[{{\"addresses\": [\"{address}\"], \"start\": 1, \"end\": 1000}}]");
    assert_rpc_parity("getaddressbalance", &addresses, node, zaino, &[]).await?;
    assert_rpc_parity("getaddressutxos", &addresses, node, zaino, &[]).await?;
    assert_rpc_parity("getaddresstxids", &ranged, node, zaino, &[]).await?;
    Ok(())
}

/// Zaino's own renderer gives the node's verbose object for the mined
/// transaction `txid`.
async fn renders_as_the_node(node: &JsonRpcClient, txid: &str, tip: u32) -> Result<()> {
    let object = node
        .call_value("getrawtransaction", json!([txid, 1]))
        .await?;
    let expected = parse_transaction_object(&object)?;
    let height = expected.height.context("a mined transaction")?;
    let mut hash = [0u8; 32];
    hash.copy_from_slice(&hex::decode(
        object["blockhash"].as_str().context("blockhash")?,
    )?);
    hash.reverse();
    let rendered = render_transaction(
        &expected.hex,
        Placement::BestChain {
            height,
            confirmations: BlockConfirmations::of_best_chain_block(height, Height::try_from(tip)?),
            block_hash: BlockHash::from(hash),
            time: expected.block_time.context("blocktime")?,
        },
        None,
        Network::Regtest,
    )?;
    assert_eq!(rendered, expected, "{txid}");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pq_coin_is_funded_spent_and_served() -> Result<()> {
    let heights = regtest_heights(Some(NU8));
    let state = chain_state::<Zakurad>("zakura", heights, BASE).await?;
    let zakurad = Zakurad::launch(
        ZakuradConfig::regtest(heights)
            .state_from(&state)
            .expect_height(BASE),
    )
    .await?;
    let zainod = Zainod::launch(IndexerConfig::json_rpc(&zakurad)).await?;
    zainod.wait_for_block(BASE, READY).await?;
    let (node, zaino) = (zakurad.rpc(), zainod.json_rpc());
    let miner = op_true_address()?;
    let signer = PqSigner::from_seed(1);
    let pq = signer.lookup_address()?;

    // below NU8
    address_parity(node, &zaino, &miner).await?;
    address_parity(node, &zaino, pq.as_str()).await?;
    let upgrades = zaino.call_value("getblockchaininfo", json!([])).await?;
    let nu8 = upgrades["upgrades"]
        .as_object()
        .context("upgrades")?
        .values()
        .find(|upgrade| upgrade["name"] == "NU8")
        .context("NU8 is scheduled")?;
    assert_eq!(nu8["activationheight"], json!(NU8));
    assert_eq!(nu8["status"], json!("pending"));

    // across activation: a v7 coinbase with both lockbox deposits
    zakurad.generate_blocks(NU8 - BASE).await?;
    zainod.wait_for_block(NU8, READY).await?;
    let at = format!("[\"{NU8}\", 2]");
    let block = assert_rpc_parity("getblock", &at, node, &zaino, &[]).await?;
    let coinbase = &block["tx"][0];
    assert_eq!(coinbase["version"], json!(7));
    let subsidy = coinbase["coinbase"]["blockSubsidyZat"]
        .as_u64()
        .context("subsidy")?;
    let deposits: Vec<u64> = coinbase["coinbase"]["lockboxDeposits"]
        .as_array()
        .context("deposits")?
        .iter()
        .filter_map(|deposit| deposit["valueZat"].as_u64())
        .collect();
    assert_eq!(
        deposits,
        [subsidy * DEFERRED_SHARE / 100, subsidy * FDLDF_SHARE / 100]
    );
    renders_as_the_node(node, coinbase["txid"].as_str().context("txid")?, NU8).await?;
    let info = zainod.indexer_info().await?;
    assert!(info.pq_transparent_support && info.pq_compact_support);

    // fund a PQ coin; the indexer's mempool serves it
    let funded: Built = signer.fund(coinbase_coin(node, 3).await?, PQ_VALUE)?;
    let trailing = json!([format!("{}00", hex::encode(&funded.bytes))]);
    let ours = zaino
        .call_value("sendrawtransaction", trailing.clone())
        .await;
    let theirs = node.call_value("sendrawtransaction", trailing).await;
    assert!(theirs.is_err(), "trailing bytes are refused: {theirs:?}");
    assert_eq!(
        ours.err().map(|error| error.to_string()),
        theirs.err().map(|error| error.to_string())
    );
    assert_eq!(
        zakurad.send_raw_transaction(&funded.bytes).await?,
        funded.txid_hex()
    );
    in_mempool(&zaino, &funded.txid_hex()).await?;
    let listed = assert_rpc_parity("getrawmempool", "[true]", node, &zaino, &[]).await?;
    assert_eq!(
        listed[funded.txid_hex()]["descendantfees"],
        json!(funded.fee)
    );
    let mut pending = zainod
        .grpc()
        .get_mempool_tx(GetMempoolTxRequest {
            exclude_txid_suffixes: Vec::new(),
            pool_types: vec![PoolType::PqTransparent as i32],
        })
        .await?
        .into_inner();
    let pending = pending
        .message()
        .await?
        .context("a pending PQ transaction")?;
    assert_eq!(pending.txid, funded.txid.to_vec());
    assert_eq!(pending.pq_vout.len(), 1);
    assert_eq!(
        (pending.pq_vout[0].value, pending.pq_vout[0].index),
        (PQ_VALUE, 1)
    );

    let funded_at = zakurad.generate_blocks(1).await?;
    zainod.wait_for_block(funded_at, READY).await?;
    address_parity(node, &zaino, pq.as_str()).await?;
    address_parity(node, &zaino, &miner).await?;
    // the block's coinbase claims the subsidy the lockboxes leave and four
    // tenths of the fee; the rest of the fee leaves circulation (ZIP 235)
    let at = format!("[\"{funded_at}\", 2]");
    let mined = assert_rpc_parity("getblock", &at, node, &zaino, &[]).await?;
    let paid: u64 = mined["tx"][0]["vout"]
        .as_array()
        .context("vout")?
        .iter()
        .filter_map(|out| out["valueZat"].as_u64())
        .sum();
    let removed = funded.fee * 6 / 10;
    assert_eq!(
        paid,
        subsidy - deposits.iter().sum::<u64>() + funded.fee - removed
    );
    let fee_delta = mined["tx"][0]["valuePoolDeltas"]
        .as_array()
        .context("deltas")?
        .iter()
        .find(|delta| delta["bundleType"] == json!(5))
        .context("the coinbase's fee delta")?;
    assert_eq!(fee_delta["valueZat"], json!(funded.fee));
    // Zaino serves its own chain work; Zakura's is a placeholder 0
    let chain = assert_rpc_parity("getblockchaininfo", "", node, &zaino, &["chainwork"]).await?;
    assert_eq!(chain["nsmValueBalance"]["chainValueZat"], json!(removed));
    assert_eq!(chain["nsmValueBalanceZat"], json!(removed));
    let lower = zaino
        .call_value("getaddressutxos", json!([{ "addresses": [pq.as_str()] }]))
        .await?;
    let upper = zaino
        .call_value(
            "getaddressutxos",
            json!([{ "addresses": [pq.as_str().to_uppercase()] }]),
        )
        .await?;
    assert_eq!(lower, upper);
    assert_eq!(lower[0]["address"], json!(pq.as_str()));
    assert_eq!(lower[0]["script"], json!(""));
    assert_eq!(lower[0]["satoshis"], json!(PQ_VALUE));
    assert_eq!(lower[0]["outputIndex"], json!(1));
    let txid = funded.txid_hex();
    let raw = format!("[\"{txid}\", 1]");
    let object = assert_rpc_parity("getrawtransaction", &raw, node, &zaino, &[]).await?;
    assert_eq!(object["pqvout"][0]["parameterSet"], json!("bonsai"));
    assert_eq!(
        object["pqvout"][0]["commitment"],
        json!(hex::encode(signer.commitment()))
    );
    renders_as_the_node(node, &txid, funded_at).await?;

    let utxos = zainod
        .get_address_utxos(vec![pq.as_str().to_owned()], 0, 0)
        .await?;
    let [utxo] = utxos.as_slice() else {
        anyhow::bail!("one PQ coin, served {}", utxos.len());
    };
    let lock = utxo.pq.as_ref().context("a PQ coin")?;
    assert_eq!((lock.format, lock.scheme), (0, 1));
    assert_eq!(lock.commitment, signer.commitment().to_vec());
    assert!(utxo.script.is_empty());
    let compact = zainod.get_block(funded_at).await?;
    let funding = compact
        .vtx
        .iter()
        .find(|tx| tx.txid == funded.txid.to_vec())
        .context("the funding, in its compact block")?;
    assert_eq!(funding.pq_vout[0].commitment, signer.commitment().to_vec());
    assert_eq!(funding.fee, u32::try_from(funded.fee)?);
    let unspent = zaino
        .call_value("getspentinfo", json!([{ "txid": txid, "index": 1 }]))
        .await;
    assert!(unspent.is_err(), "the coin is unspent: {unspent:?}");

    // spend it with a signed PQ input
    let spent: Built = signer.spend(Coin {
        txid: funded.txid,
        index: 1,
        value: PQ_VALUE,
    })?;
    assert_eq!(
        zakurad.send_raw_transaction(&spent.bytes).await?,
        spent.txid_hex()
    );
    in_mempool(&zaino, &spent.txid_hex()).await?;
    let spent_at = zakurad.generate_blocks(1).await?;
    zainod.wait_for_block(spent_at, READY).await?;
    address_parity(node, &zaino, pq.as_str()).await?;
    address_parity(node, &zaino, &miner).await?;
    let raw = format!("[\"{}\", 1]", spent.txid_hex());
    let object = assert_rpc_parity("getrawtransaction", &raw, node, &zaino, &[]).await?;
    assert_eq!(object["pqvin"][0]["txid"], json!(txid));
    assert_eq!(object["pqvin"][0]["vout"], json!(1));
    renders_as_the_node(node, &spent.txid_hex(), spent_at).await?;

    // what only Zaino serves
    assert_eq!(
        zaino
            .call_value("getspentinfo", json!([{ "txid": txid, "index": 1 }]))
            .await?,
        json!({ "txid": spent.txid_hex(), "index": 0, "inputList": "pqvin", "height": spent_at })
    );
    let deltas = zaino
        .call_value("getaddressdeltas", json!([{ "addresses": [pq.as_str()] }]))
        .await?;
    let deltas: Vec<(i64, &Value, &Value)> = deltas
        .as_array()
        .context("deltas")?
        .iter()
        .map(|delta| {
            (
                delta["satoshis"].as_i64().unwrap_or(0),
                &delta["index"],
                &delta["height"],
            )
        })
        .collect();
    let value = i64::try_from(PQ_VALUE)?;
    assert_eq!(
        deltas,
        [
            (value, &json!(1), &json!(funded_at)),
            (-value, &json!(0), &json!(spent_at)),
        ]
    );
    let hash = zakurad.best_block_hash().await?;
    let block_deltas = zaino.call_value("getblockdeltas", json!([hash])).await?;
    let debit = block_deltas["deltas"]
        .as_array()
        .context("deltas")?
        .iter()
        .find(|delta| delta["txid"] == json!(spent.txid_hex()))
        .context("the spend's delta")?;
    assert_eq!(
        debit["pqinputs"],
        json!([{
            "address": pq.as_str(), "satoshis": -value, "index": 0, "prevtxid": txid, "prevout": 1,
        }])
    );
    let set = zaino.call_value("gettxoutsetinfo", json!([])).await?;
    assert_eq!(set["height"], json!(spent_at));
    let ranged = zainod
        .get_block_range_with_pools(funded_at, spent_at, vec![PoolType::PqTransparent as i32])
        .await?;
    let lists: Vec<(usize, usize)> = ranged
        .iter()
        .flat_map(|block| &block.vtx)
        .map(|tx| (tx.pq_vin.len(), tx.pq_vout.len()))
        .collect();
    assert_eq!(lists, [(0, 1), (1, 0)]);

    // every other method both serve
    for method in [
        "getinfo",
        "getbestblockhash",
        "getblockcount",
        "getdifficulty",
        "getmininginfo",
        "getnetworksolps",
        "getpeerinfo",
        "getnetworkinfo",
        "getchaintips",
        "getstandardfee",
        "getrawmempool",
        "getblocksubsidy",
        "ping",
    ] {
        assert_rpc_parity(method, "", node, &zaino, &[]).await?;
    }
    // `usage` is each one's own memory
    assert_rpc_parity("getmempoolinfo", "", node, &zaino, &["usage"]).await?;
    for pool in ["sapling", "orchard", "ironwood"] {
        let from = format!("[\"{pool}\", 0]");
        assert_rpc_parity("z_getsubtreesbyindex", &from, node, &zaino, &[]).await?;
    }
    for height in [2, BASE, NU8, funded_at, spent_at] {
        let hash =
            assert_rpc_parity("getblockhash", &format!("[{height}]"), node, &zaino, &[]).await?;
        let subsidy = format!("[{height}]");
        assert_rpc_parity("getblocksubsidy", &subsidy, node, &zaino, &[]).await?;
        for verbosity in [0, 1, 2] {
            let at = format!("[\"{height}\", {verbosity}]");
            assert_rpc_parity("getblock", &at, node, &zaino, &[]).await?;
        }
        assert_rpc_parity("getblock", &format!("[{hash}, 2]"), node, &zaino, &[]).await?;
        let raw = format!("[{hash}, false]");
        assert_rpc_parity("getblockheader", &raw, node, &zaino, &[]).await?;
        let header = format!("[{hash}, true]");
        assert_rpc_parity("getblockheader", &header, node, &zaino, &["chainwork"]).await?;
        let trees = format!("[\"{height}\"]");
        assert_rpc_parity("z_gettreestate", &trees, node, &zaino, &[]).await?;
    }
    for id in [funded.txid_hex(), spent.txid_hex()] {
        assert_rpc_parity(
            "getrawtransaction",
            &format!("[\"{id}\", 0]"),
            node,
            &zaino,
            &[],
        )
        .await?;
        for index in [0, 1, 2] {
            for mempool in [true, false] {
                let output = format!("[\"{id}\", {index}, {mempool}]");
                assert_rpc_parity("gettxout", &output, node, &zaino, &[]).await?;
            }
        }
    }
    let upper = pq.as_str().to_uppercase();
    for address in [
        miner.as_str(),
        pq.as_str(),
        upper.as_str(),
        ORCHARD_MINER_ADDRESS,
        SAPLING_MINER_ADDRESS,
    ] {
        let one = format!("[\"{address}\"]");
        assert_rpc_parity("validateaddress", &one, node, &zaino, &[]).await?;
        assert_rpc_parity("z_validateaddress", &one, node, &zaino, &[]).await?;
    }
    // Zaino reads these as zebrad and `zcash_address` do; Zakura refuses both
    let with_pq = signer.unified_address_beside_orchard(ORCHARD_MINER_ADDRESS)?;
    for address in [with_pq, ORCHARD_MINER_ADDRESS.to_uppercase()] {
        let ours = zaino
            .call_value("z_validateaddress", json!([address]))
            .await?;
        assert_eq!(ours["isvalid"], json!(true), "{ours}");
    }
    // Zakura serves no verbosity 3; Zaino refuses it in the node's words
    let refused = json!([spent_at.to_string(), 3]);
    let ours = zaino.call_value("getblock", refused.clone()).await;
    let theirs = node.call_value("getblock", refused).await;
    assert_eq!(
        ours.err().map(|error| error.to_string()),
        theirs.err().map(|error| error.to_string())
    );
    let unknown = json!(["11".repeat(32), 1]);
    let ours = zaino.call_value("getrawtransaction", unknown.clone()).await;
    let theirs = node.call_value("getrawtransaction", unknown).await;
    assert_eq!(
        ours.err().map(|error| error.to_string()),
        theirs.err().map(|error| error.to_string())
    );
    Ok(())
}

/// A reorg that drops the block holding a PQ funding: the indexer follows
/// the node to the longer branch, where the coin does not exist.
#[tokio::test(flavor = "multi_thread")]
async fn a_reorg_across_a_v7_block_is_followed() -> Result<()> {
    let heights = regtest_heights(Some(NU8));
    let state = chain_state::<Zakurad>("zakura", heights, BASE).await?;
    let config = ZakuradConfig::regtest(heights)
        .state_from(&state)
        .expect_height(BASE);
    let zakurad = Zakurad::launch(config.clone()).await?;
    let other = Zakurad::launch(config).await?;
    let zainod = Zainod::launch(IndexerConfig::json_rpc(&zakurad)).await?;
    let (node, zaino) = (zakurad.rpc(), zainod.json_rpc());
    let signer = PqSigner::from_seed(2);
    let pq = signer.lookup_address()?;

    zakurad.generate_blocks(NU8 - BASE).await?;
    let funded = signer.fund(coinbase_coin(node, 4).await?, PQ_VALUE)?;
    zakurad.send_raw_transaction(&funded.bytes).await?;
    let funded_at = zakurad.generate_blocks(1).await?;
    zainod.wait_for_block(funded_at, READY).await?;
    let held = zaino
        .call_value("getaddressbalance", json!([{ "addresses": [pq.as_str()] }]))
        .await?;
    assert_eq!(held["balance"], json!(PQ_VALUE));

    // a longer branch from the same base, without the funding
    let longer = other.generate_blocks(funded_at - BASE + 2).await?;
    for height in BASE + 1..=longer {
        zakurad
            .submit_block(&other.raw_block(height).await?)
            .await?;
    }
    assert_eq!(
        zakurad.best_block_hash().await?,
        other.best_block_hash().await?
    );
    zainod.wait_for_block(longer, READY).await?;
    let tip = other.best_block_hash().await?;
    process::poll(
        "the indexer reorganising to the longer branch",
        Duration::from_millis(100),
        READY,
        || async {
            let best = zaino.call_value("getbestblockhash", json!([])).await.ok()?;
            (best == json!(tip)).then_some(())
        },
    )
    .await?;
    address_parity(node, &zaino, pq.as_str()).await?;
    address_parity(node, &zaino, &op_true_address()?).await?;
    let gone = zaino
        .call_value("getaddressbalance", json!([{ "addresses": [pq.as_str()] }]))
        .await?;
    assert_eq!(gone["balance"], json!(0));
    let at = format!("[\"{funded_at}\", 2]");
    assert_rpc_parity("getblock", &at, node, &zaino, &[]).await?;
    Ok(())
}

/// An indexer restarted over its own database, against the same node,
/// answers as before for a PQ address.
#[tokio::test(flavor = "multi_thread")]
async fn a_restarted_indexer_answers_the_same() -> Result<()> {
    let heights = regtest_heights(Some(NU8));
    let state = chain_state::<Zakurad>("zakura", heights, BASE).await?;
    let zakurad = Zakurad::launch(
        ZakuradConfig::regtest(heights)
            .state_from(&state)
            .expect_height(BASE),
    )
    .await?;
    let zainod = Zainod::launch(IndexerConfig::json_rpc(&zakurad)).await?;
    let node = zakurad.rpc();
    let signer = PqSigner::from_seed(3);
    let pq = signer.lookup_address()?;

    zakurad.generate_blocks(NU8 - BASE).await?;
    let funded = signer.fund(coinbase_coin(node, 2).await?, PQ_VALUE)?;
    zakurad.send_raw_transaction(&funded.bytes).await?;
    let tip = zakurad.generate_blocks(3).await?;
    zainod.wait_for_block(tip, READY).await?;
    let requests = [
        ("getaddressbalance", json!([{ "addresses": [pq.as_str()] }])),
        ("getaddressutxos", json!([{ "addresses": [pq.as_str()] }])),
        ("getaddressdeltas", json!([{ "addresses": [pq.as_str()] }])),
        ("gettxoutsetinfo", json!([])),
    ];
    let mut before = Vec::new();
    for (method, params) in &requests {
        before.push(zainod.json_rpc().call_value(method, params.clone()).await?);
    }
    assert_eq!(before[0]["balance"], json!(PQ_VALUE));

    let (db, _kept) = zainod.stop_keeping_db().await?;
    let restarted = Zainod::launch(IndexerConfig::json_rpc(&zakurad).db_from(db)).await?;
    restarted.wait_for_block(tip, READY).await?;
    for ((method, params), before) in requests.iter().zip(before) {
        let after = restarted
            .json_rpc()
            .call_value(method, params.clone())
            .await?;
        assert_eq!(after, before, "{method}");
    }
    address_parity(node, &restarted.json_rpc(), pq.as_str()).await?;
    Ok(())
}

/// A v7 coinbase paying a PQ receiver (Zakura from `2993e029d`): the coin
/// is indexed and served as the node serves it, and spent once mature.
#[tokio::test(flavor = "multi_thread")]
async fn a_coinbase_paying_a_pq_receiver_is_served() -> Result<()> {
    let heights = regtest_heights(Some(NU8));
    let state = chain_state::<Zakurad>("zakura", heights, BASE).await?;
    let first = Zakurad::launch(
        ZakuradConfig::regtest(heights)
            .state_from(&state)
            .expect_height(BASE),
    )
    .await?;
    first.generate_blocks(NU8 - 1 - BASE).await?;
    let below = tempfile::tempdir()?;
    let below = below.path().join("state");
    first.snapshot(&below).await?;
    let signer = PqSigner::from_seed(4);
    let pq = signer.lookup_address()?;
    // a PQ receiver is payable only by a v7 coinbase, so from NU8
    let zakurad = Zakurad::launch(
        ZakuradConfig::regtest(heights)
            .state_from(&below)
            .expect_height(NU8 - 1)
            .mine_to_address(pq.as_str()),
    )
    .await?;
    let zainod = Zainod::launch(IndexerConfig::json_rpc(&zakurad)).await?;
    let (node, zaino) = (zakurad.rpc(), zainod.json_rpc());

    zakurad.generate_blocks(1).await?;
    zainod.wait_for_block(NU8, READY).await?;
    let at = format!("[\"{NU8}\", 2]");
    let block = assert_rpc_parity("getblock", &at, node, &zaino, &[]).await?;
    let coinbase = &block["tx"][0];
    let paid = &coinbase["pqvout"][0];
    let reward = paid["valueZat"].as_u64().context("valueZat")?;
    let index = u32::try_from(paid["n"].as_u64().context("n")?)?;
    assert_eq!(paid["commitment"], json!(hex::encode(signer.commitment())));
    let txid = coinbase["txid"].as_str().context("txid")?.to_owned();
    renders_as_the_node(node, &txid, NU8).await?;
    address_parity(node, &zaino, pq.as_str()).await?;
    let held = zaino
        .call_value("getaddressbalance", json!([{ "addresses": [pq.as_str()] }]))
        .await?;
    assert_eq!(held["balance"], json!(reward));
    let utxos = zainod
        .get_address_utxos(vec![pq.as_str().to_owned()], 0, 0)
        .await?;
    let [utxo] = utxos.as_slice() else {
        anyhow::bail!("one PQ coin, served {}", utxos.len());
    };
    assert_eq!(
        (utxo.value_zat, utxo.index),
        (i64::try_from(reward)?, i32::try_from(index)?)
    );
    let compact = zainod.get_block(NU8).await?;
    assert_eq!(
        compact.vtx[0].pq_vout[0].commitment,
        signer.commitment().to_vec()
    );

    let mature = zakurad.generate_blocks(100).await?;
    zainod.wait_for_block(mature, READY).await?;
    let mut wire = [0u8; 32];
    wire.copy_from_slice(&hex::decode(&txid)?);
    wire.reverse();
    let spent: Built = signer.spend(Coin {
        txid: wire,
        index,
        value: reward,
    })?;
    assert_eq!(
        zakurad.send_raw_transaction(&spent.bytes).await?,
        spent.txid_hex()
    );
    in_mempool(&zaino, &spent.txid_hex()).await?;
    let spent_at = zakurad.generate_blocks(1).await?;
    zainod.wait_for_block(spent_at, READY).await?;
    address_parity(node, &zaino, pq.as_str()).await?;
    let raw = format!("[\"{}\", 1]", spent.txid_hex());
    assert_rpc_parity("getrawtransaction", &raw, node, &zaino, &[]).await?;
    assert_eq!(
        zaino
            .call_value("getspentinfo", json!([{ "txid": txid, "index": index }]))
            .await?,
        json!({ "txid": spent.txid_hex(), "index": 0, "inputList": "pqvin", "height": spent_at })
    );
    for height in [NU8, mature, spent_at] {
        let at = format!("[\"{height}\", 2]");
        assert_rpc_parity("getblock", &at, node, &zaino, &[]).await?;
    }
    Ok(())
}
