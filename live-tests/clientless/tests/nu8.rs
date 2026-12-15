//! Zaino over a zebrad regtest that crosses NU8, on both backends: v7
//! coinbases, a PQ coin funded and spent here, and every answer compared
//! with the node's own.

use std::time::Duration;

use anyhow::{ensure, Context, Result};
use rstest::rstest;
use serde_json::{json, Value};
use zaino_encoding::{render_transaction, Placement};
use zaino_primitives::types::{BlockConfirmations, BlockHash, Height, Network};
use zaino_proto::proto::service::{GetMempoolTxRequest, PoolType};
use zaino_source_zcash_rpc::parse_transaction_object;
use zaino_testutils::zakurad::{op_true_address, regtest_heights};
use zaino_testutils::{
    assert_rpc_parity, process, Backend, IndexerConfig, JsonRpcClient, Validator as _, Zainod,
    Zebrad, ZebradConfig, ORCHARD_MINER_ADDRESS, SAPLING_MINER_ADDRESS,
};
use zakura::{with_excess_padding, with_nonzero_padding, Bech32, Bech32m, Built, Coin, PqSigner};

/// NU8's first block.
const NU8: u32 = 106;
/// Below NU8, with the first coinbases mature.
const BASE: u32 = 104;
const READY: Duration = Duration::from_secs(180);
/// What a funding locks to the PQ key.
const PQ_VALUE: u64 = 50_000_000;
/// ZIP 320's test vector under the regtest prefix.
const TEX: &str = "texregtest1s2rt77ggv6q989lr49rkgzmh5slsksa990zqpk";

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

/// Both answer `method(params)` with the same error.
async fn refused_alike(
    method: &'static str,
    params: Value,
    node: &JsonRpcClient,
    zaino: &JsonRpcClient,
) -> Result<()> {
    let ours = zaino.call_value(method, params.clone()).await;
    let theirs = node.call_value(method, params).await;
    ensure!(theirs.is_err(), "{method}: the node answered {theirs:?}");
    assert_eq!(
        ours.err().map(|error| error.to_string()),
        theirs.err().map(|error| error.to_string()),
        "{method}"
    );
    Ok(())
}

#[rstest]
#[case::fetch(Backend::Fetch)]
#[case::state(Backend::State)]
#[tokio::test(flavor = "multi_thread")]
async fn a_pq_coin_is_funded_spent_and_served(#[case] backend: Backend) -> Result<()> {
    let miner = op_true_address()?;
    let zebrad = Zebrad::launch(
        ZebradConfig::regtest(regtest_heights(Some(NU8))).mine_to_address(miner.as_str()),
    )
    .await?;
    zebrad.generate_blocks(BASE - 1).await?;
    let zainod = Zainod::launch(IndexerConfig::new(&zebrad, backend)).await?;
    zainod.wait_for_block(BASE, READY).await?;
    let (node, zaino) = (zebrad.rpc(), zainod.json_rpc());
    let signer = PqSigner::from_seed(1);
    let pq = signer.lookup_address()?;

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

    zebrad.generate_blocks(NU8 - BASE).await?;
    zainod.wait_for_block(NU8, READY).await?;
    let at = format!("[\"{NU8}\", 2]");
    let block = assert_rpc_parity("getblock", &at, node, &zaino, &[]).await?;
    let coinbase = &block["tx"][0];
    assert_eq!(coinbase["version"], json!(7));
    assert!(coinbase["coinbase"]["blockSubsidyZat"].as_u64().is_some());
    renders_as_the_node(node, coinbase["txid"].as_str().context("txid")?, NU8).await?;
    let info = zainod.indexer_info().await?;
    assert!(info.pq_transparent_support && info.pq_compact_support);

    let funded: Built = signer.fund(coinbase_coin(node, 3).await?, PQ_VALUE)?;
    let trailing = json!([format!("{}00", hex::encode(&funded.bytes))]);
    refused_alike("sendrawtransaction", trailing, node, &zaino).await?;
    assert_eq!(
        zaino
            .call_value("sendrawtransaction", json!([hex::encode(&funded.bytes)]))
            .await?,
        json!(funded.txid_hex())
    );
    in_mempool(&zaino, &funded.txid_hex()).await?;
    let listed = assert_rpc_parity("getrawmempool", "[true]", node, &zaino, &[]).await?;
    assert_eq!(
        listed[funded.txid_hex()]["descendantfees"],
        json!(funded.fee)
    );

    let funded_at = zebrad.generate_blocks(1).await?;
    zainod.wait_for_block(funded_at, READY).await?;
    address_parity(node, &zaino, pq.as_str()).await?;
    address_parity(node, &zaino, &miner).await?;
    let at = format!("[\"{funded_at}\", 2]");
    assert_rpc_parity("getblock", &at, node, &zaino, &[]).await?;
    // Zaino serves its own chain work; zebrad's is a placeholder 0
    let chain = assert_rpc_parity("getblockchaininfo", "", node, &zaino, &["chainwork"]).await?;
    let pools: Vec<&Value> = chain["valuePools"]
        .as_array()
        .context("valuePools")?
        .iter()
        .map(|pool| &pool["id"])
        .collect();
    assert_eq!(pools.last(), Some(&&json!("fdldf")));
    let utxos = zaino
        .call_value("getaddressutxos", json!([{ "addresses": [pq.as_str()] }]))
        .await?;
    assert_eq!(utxos[0]["address"], json!(pq.as_str()));
    assert_eq!(utxos[0]["script"], json!(""));
    assert_eq!(utxos[0]["satoshis"], json!(PQ_VALUE));
    assert_eq!(utxos[0]["outputIndex"], json!(1));
    let txid = funded.txid_hex();
    let raw = format!("[\"{txid}\", 1]");
    let object = assert_rpc_parity("getrawtransaction", &raw, node, &zaino, &[]).await?;
    assert_eq!(object["pqvout"][0]["parameterSet"], json!("bonsai"));
    renders_as_the_node(node, &txid, funded_at).await?;
    let served = zainod
        .get_address_utxos(vec![pq.as_str().to_owned()], 0, 0)
        .await?;
    let [utxo] = served.as_slice() else {
        anyhow::bail!("one PQ coin, served {}", served.len());
    };
    let lock = utxo.pq.as_ref().context("a PQ coin")?;
    assert_eq!(lock.commitment, signer.commitment().to_vec());

    let spent: Built = signer.spend(Coin {
        txid: funded.txid,
        index: 1,
        value: PQ_VALUE,
    })?;
    assert_eq!(
        zaino
            .call_value("sendrawtransaction", json!([hex::encode(&spent.bytes)]))
            .await?,
        json!(spent.txid_hex())
    );
    in_mempool(&zaino, &spent.txid_hex()).await?;
    let spent_at = zebrad.generate_blocks(1).await?;
    zainod.wait_for_block(spent_at, READY).await?;
    address_parity(node, &zaino, pq.as_str()).await?;
    address_parity(node, &zaino, &miner).await?;
    let raw = format!("[\"{}\", 1]", spent.txid_hex());
    let object = assert_rpc_parity("getrawtransaction", &raw, node, &zaino, &[]).await?;
    assert_eq!(object["pqvin"][0]["txid"], json!(txid));
    renders_as_the_node(node, &spent.txid_hex(), spent_at).await?;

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
    let hash = zebrad.best_block_hash().await?;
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
    let ranged = zainod
        .get_block_range_with_pools(funded_at, spent_at, vec![PoolType::PqTransparent as i32])
        .await?;
    let lists: Vec<(usize, usize)> = ranged
        .iter()
        .flat_map(|block| &block.vtx)
        .map(|tx| (tx.pq_vin.len(), tx.pq_vout.len()))
        .collect();
    assert_eq!(lists, [(0, 1), (1, 0)]);

    for method in [
        "getinfo",
        "getbestblockhash",
        "getblockcount",
        "getdifficulty",
        "getmininginfo",
        "getnetworksolps",
        "getpeerinfo",
        "getnetworkinfo",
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
        for verbosity in [0, 1, 2, 3] {
            let at = format!("[\"{height}\", {verbosity}]");
            assert_rpc_parity("getblock", &at, node, &zaino, &[]).await?;
        }
        let header = format!("[{hash}, true]");
        assert_rpc_parity("getblockheader", &header, node, &zaino, &["chainwork"]).await?;
        let trees = format!("[\"{height}\"]");
        assert_rpc_parity("z_gettreestate", &trees, node, &zaino, &[]).await?;
    }
    for id in [funded.txid_hex(), spent.txid_hex()] {
        for index in [0, 1, 2] {
            let output = format!("[\"{id}\", {index}, true]");
            assert_rpc_parity("gettxout", &output, node, &zaino, &[]).await?;
        }
    }
    let upper = pq.as_str().to_uppercase();
    let with_pq = signer.unified_address_beside_orchard(ORCHARD_MINER_ADDRESS)?;
    let with_pq_upper = with_pq.to_uppercase();
    let orchard_upper = ORCHARD_MINER_ADDRESS.to_uppercase();
    let sapling_upper = SAPLING_MINER_ADDRESS.to_uppercase();
    for address in [
        sapling_upper.as_str(),
        miner.as_str(),
        pq.as_str(),
        upper.as_str(),
        with_pq.as_str(),
        with_pq_upper.as_str(),
        ORCHARD_MINER_ADDRESS,
        orchard_upper.as_str(),
        SAPLING_MINER_ADDRESS,
    ] {
        let one = format!("[\"{address}\"]");
        assert_rpc_parity("validateaddress", &one, node, &zaino, &[]).await?;
        assert_rpc_parity("z_validateaddress", &one, node, &zaino, &[]).await?;
    }
    let tex = format!("[\"{TEX}\"]");
    assert_rpc_parity("validateaddress", &tex, node, &zaino, &[]).await?;
    // on regtest zebrad's z_validateaddress refuses its own TEX prefix
    let valid = zaino.call_value("z_validateaddress", json!([TEX])).await?;
    assert_eq!(valid["isvalid"], json!(true), "{valid}");
    for malformed in [
        with_nonzero_padding::<Bech32>(SAPLING_MINER_ADDRESS)?,
        with_nonzero_padding::<Bech32m>(ORCHARD_MINER_ADDRESS)?,
        with_excess_padding::<Bech32m>(TEX)?,
        "9".repeat(100_000),
    ] {
        let one = format!("[\"{malformed}\"]");
        for method in ["validateaddress", "z_validateaddress"] {
            let answer = assert_rpc_parity(method, &one, node, &zaino, &[]).await?;
            assert_eq!(answer, json!({ "isvalid": false }), "{method}");
        }
    }
    let valid = zaino
        .call_value("z_validateaddress", json!([with_pq]))
        .await?;
    assert_eq!(valid["isvalid"], json!(true), "{valid}");
    refused_alike(
        "getrawtransaction",
        json!(["11".repeat(32), 1]),
        node,
        &zaino,
    )
    .await?;
    Ok(())
}

/// A PQ coin spent before it is mined (ZIP 273): both transactions pend
/// together, then land in one block.
#[rstest]
#[case::fetch(Backend::Fetch)]
#[case::state(Backend::State)]
#[tokio::test(flavor = "multi_thread")]
async fn an_unmined_pq_coin_is_spent(#[case] backend: Backend) -> Result<()> {
    let miner = op_true_address()?;
    let zebrad = Zebrad::launch(
        ZebradConfig::regtest(regtest_heights(Some(NU8))).mine_to_address(miner.as_str()),
    )
    .await?;
    let tip = zebrad.generate_blocks(NU8 - 1).await?;
    let zainod = Zainod::launch(IndexerConfig::new(&zebrad, backend)).await?;
    zainod.wait_for_block(tip, READY).await?;
    let (node, zaino) = (zebrad.rpc(), zainod.json_rpc());
    let signer = PqSigner::from_seed(1);
    let pq = signer.lookup_address()?;

    let funded = signer.fund(coinbase_coin(node, 3).await?, PQ_VALUE)?;
    let spent = signer.spend(Coin {
        txid: funded.txid,
        index: 1,
        value: PQ_VALUE,
    })?;
    for built in [&funded, &spent] {
        assert_eq!(
            zaino
                .call_value("sendrawtransaction", json!([hex::encode(&built.bytes)]))
                .await?,
            json!(built.txid_hex())
        );
        in_mempool(&zaino, &built.txid_hex()).await?;
    }
    let listed = assert_rpc_parity("getrawmempool", "[true]", node, &zaino, &[]).await?;
    assert_eq!(
        listed[spent.txid_hex()]["depends"],
        json!([funded.txid_hex()])
    );
    for txid in [funded.txid_hex(), spent.txid_hex()] {
        let raw = format!("[\"{txid}\", 1]");
        assert_rpc_parity("getrawtransaction", &raw, node, &zaino, &[]).await?;
    }
    let spender = json!([{ "txid": funded.txid_hex(), "index": 1 }]);
    assert_eq!(
        zaino.call_value("getspentinfo", spender.clone()).await?,
        json!({ "txid": spent.txid_hex(), "index": 0, "inputList": "pqvin", "height": -1 })
    );
    let mut pending = zainod
        .grpc()
        .get_mempool_tx(GetMempoolTxRequest {
            exclude_txid_suffixes: Vec::new(),
            pool_types: vec![PoolType::PqTransparent as i32],
        })
        .await?
        .into_inner();
    let mut lists = Vec::new();
    while let Some(tx) = pending.message().await? {
        lists.push((tx.pq_vin.len(), tx.pq_vout.len()));
    }
    lists.sort_unstable();
    assert_eq!(lists, [(0, 1), (1, 0)]);

    let mined = zebrad.generate_blocks(1).await?;
    zainod.wait_for_block(mined, READY).await?;
    for verbosity in [1, 2, 3] {
        let at = format!("[\"{mined}\", {verbosity}]");
        let block = assert_rpc_parity("getblock", &at, node, &zaino, &[]).await?;
        assert_eq!(block["tx"].as_array().context("tx")?.len(), 3);
    }
    address_parity(node, &zaino, pq.as_str()).await?;
    address_parity(node, &zaino, &miner).await?;
    assert_eq!(
        zaino.call_value("getspentinfo", spender).await?,
        json!({ "txid": spent.txid_hex(), "index": 0, "inputList": "pqvin", "height": mined })
    );
    Ok(())
}

#[rstest]
#[case::fetch(Backend::Fetch)]
#[case::state(Backend::State)]
#[tokio::test(flavor = "multi_thread")]
async fn a_frozen_shielded_pool_is_reported(#[case] backend: Backend) -> Result<()> {
    let zebrad = Zebrad::launch(
        ZebradConfig::regtest(regtest_heights(Some(NU8))).freeze_pool("sapling", BASE),
    )
    .await?;
    zebrad.generate_blocks(2).await?;
    let zainod = Zainod::launch(IndexerConfig::new(&zebrad, backend)).await?;
    zainod.wait_for_block(2, READY).await?;
    let chain = assert_rpc_parity(
        "getblockchaininfo",
        "",
        zebrad.rpc(),
        &zainod.json_rpc(),
        &["chainwork"],
    )
    .await?;
    assert_eq!(
        chain["shieldedPoolFreezes"],
        json!({ "sapling": { "height": BASE, "source": "configured" } })
    );
    Ok(())
}
