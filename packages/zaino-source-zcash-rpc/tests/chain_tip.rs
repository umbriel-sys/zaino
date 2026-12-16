//! The tip is one reading: `getbestblockheightandhash`, or `getblockchaininfo`
//! on a node that refuses it.

use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use zaino_primitives::types::{BlockHash, Height};
use zaino_rpc::{RpcClient, RpcClientConfig};
use zaino_source::{FailureMode, OneShotGetChainTip, QueryError};
use zaino_source_zcash_rpc::ZcashRpcAdapter;

/// zebrad 7.1.0's regtest tip at height 100, as `getbestblockhash` shows it.
const HASH: &str = "eb695474ef88f7b1c036a899c7f4087548a9e8aff1dd8427d7e7f761b69cd7bd";

/// The same hash in zebrad's `getbestblockheightandhash` reply: its bytes in
/// internal order (captured from zebrad 7.1.0).
const HASH_BYTES: [u8; 32] = [
    189, 215, 156, 182, 97, 247, 231, 215, 39, 132, 221, 241, 175, 232, 169, 72, 117, 8, 244, 199,
    153, 168, 54, 192, 177, 247, 136, 239, 116, 84, 105, 235,
];

/// What the node answers each method with: a result, or an error code.
type Answer = fn(&str) -> Result<serde_json::Value, i64>;

/// A node answering with `answer`, logging each method asked.
async fn node(listener: TcpListener, answer: Answer, calls: Arc<Mutex<Vec<String>>>) {
    while let Ok((mut stream, _)) = listener.accept().await {
        let calls = Arc::clone(&calls);
        tokio::spawn(async move {
            let mut buf = vec![0u8; 64 * 1024];
            let Ok(n) = stream.read(&mut buf).await else {
                return;
            };
            let text = String::from_utf8_lossy(buf.get(..n).unwrap_or_default());
            let body = text.split("\r\n\r\n").nth(1).unwrap_or_default();
            let request: serde_json::Value = serde_json::from_str(body).expect("JSON-RPC request");
            let method = request["method"].as_str().unwrap_or_default().to_owned();
            let reply = match answer(&method) {
                Ok(result) => {
                    serde_json::json!({ "jsonrpc": "2.0", "id": request["id"], "result": result, "error": null })
                }
                Err(code) => serde_json::json!({
                    "jsonrpc": "2.0", "id": request["id"], "result": null,
                    "error": { "code": code, "message": "refused" },
                }),
            }
            .to_string();
            calls.lock().expect("call log").push(method);
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{reply}",
                reply.len()
            );
            stream
                .write_all(response.as_bytes())
                .await
                .expect("reply written");
        });
    }
}

async fn adapter(answer: Answer) -> (ZcashRpcAdapter, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("local addr").port();
    let calls = Arc::new(Mutex::new(Vec::new()));
    tokio::spawn(node(listener, answer, Arc::clone(&calls)));
    let rpc = RpcClient::new(RpcClientConfig {
        url: format!("http://127.0.0.1:{port}"),
        auth: None,
        ..Default::default()
    })
    .expect("RPC client");
    (ZcashRpcAdapter::new(rpc), calls)
}

fn expected() -> (BlockHash, Height) {
    (
        BlockHash::from(HASH_BYTES),
        Height::try_from(100u32).expect("a valid height"),
    )
}

fn calls(log: &Arc<Mutex<Vec<String>>>) -> Vec<String> {
    log.lock().expect("call log").clone()
}

#[tokio::test]
async fn the_tip_is_read_in_one_call() {
    let (adapter, log) = adapter(|method| match method {
        "getbestblockheightandhash" => Ok(serde_json::json!({ "height": 100, "hash": HASH_BYTES })),
        _ => Err(-32601),
    })
    .await;

    assert_eq!(adapter.get_chain_tip().await.expect("a tip"), expected());
    assert_eq!(calls(&log), ["getbestblockheightandhash"]);
}

/// A node without the method is asked `getblockchaininfo`, and never asked
/// the refused method again.
#[tokio::test]
async fn a_node_without_the_method_is_read_through_blockchain_info() {
    let (adapter, log) = adapter(|method| match method {
        "getblockchaininfo" => Ok(serde_json::json!({ "blocks": 100, "bestblockhash": HASH })),
        _ => Err(-32601),
    })
    .await;

    assert_eq!(adapter.get_chain_tip().await.expect("a tip"), expected());
    assert_eq!(adapter.get_chain_tip().await.expect("a tip"), expected());
    assert_eq!(
        calls(&log),
        [
            "getbestblockheightandhash",
            "getblockchaininfo",
            "getblockchaininfo"
        ]
    );
}

/// Only `-32601` switches the read: any other refusal is a failure, retried
/// on the same method.
#[tokio::test]
async fn another_refusal_is_a_failure_not_a_fallback() {
    let (adapter, log) = adapter(|_| Err(-28)).await;

    let Err(QueryError::NonDomain(error)) = adapter.get_chain_tip().await else {
        panic!("a refusal must be a fetch failure");
    };
    assert_eq!(error.mode, FailureMode::RpcError(-28));
    assert_eq!(calls(&log), ["getbestblockheightandhash"]);
}

/// No hash, a hash as hex rather than bytes, and a short hash are each
/// refused, never read as a tip.
#[tokio::test]
async fn a_malformed_reply_is_a_parse_failure() {
    let replies: [Answer; 3] = [
        |_| Ok(serde_json::json!({ "height": 100 })),
        |_| Ok(serde_json::json!({ "height": 100, "hash": HASH })),
        |_| Ok(serde_json::json!({ "height": 100, "hash": [1, 2, 3] })),
    ];
    for answer in replies {
        let (adapter, _log) = adapter(answer).await;
        let Err(QueryError::NonDomain(error)) = adapter.get_chain_tip().await else {
            panic!("a malformed reply must be a fetch failure");
        };
        assert_eq!(error.mode, FailureMode::Parse);
    }
}
