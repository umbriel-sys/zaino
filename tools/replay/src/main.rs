//! Serves a node's JSON-RPC with the chain cut at a tip that moves at a set
//! rate, so a zainod behind it follows blocks already mined.

use std::num::NonZeroU32;
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::routing::{get, post};
use axum::Router;
use clap::Parser;
use serde_json::{json, Value};

type Error = Box<dyn std::error::Error + Send + Sync>;

/// Attempts at one call, and the wait between them, while the node refuses for
/// load (429) or does not answer.
const ATTEMPTS: u32 = 20;
const RETRY: Duration = Duration::from_millis(50);

/// The methods that take a block, refused above the tip.
const BY_BLOCK: [&str; 3] = ["getblock", "getblockhash", "z_gettreestate"];

/// Replay a synced node's blocks to a zainod.
#[derive(Parser)]
struct Args {
    /// The node's JSON-RPC port on 127.0.0.1.
    #[arg(long)]
    node: u16,
    /// The port to serve on 127.0.0.1.
    #[arg(long)]
    listen: u16,
    /// The tip served until GET /go.
    #[arg(long)]
    start: u64,
    /// The last block served.
    #[arg(long)]
    end: u64,
    /// Blocks a second after GET /go.
    #[arg(long)]
    rate: NonZeroU32,
}

struct Replay {
    node: String,
    http: reqwest::Client,
    tip: AtomicU64,
    end: u64,
    step: Duration,
}

impl Replay {
    /// The node's answer to `body`, as sent.
    async fn forward(&self, body: Bytes) -> Result<Bytes, Error> {
        let mut last: Error = "no attempt made".into();
        for _ in 0..ATTEMPTS {
            let request = self
                .http
                .post(&self.node)
                .header("content-type", "application/json")
                .body(body.clone());
            match request.send().await {
                Ok(reply) if reply.status().as_u16() == 429 => last = "node is busy".into(),
                Ok(reply) => match reply.bytes().await {
                    Ok(bytes) => return Ok(bytes),
                    Err(error) => last = error.into(),
                },
                Err(error) => last = error.into(),
            }
            tokio::time::sleep(RETRY).await;
        }
        Err(last)
    }

    /// The node's result for `method`.
    async fn call(&self, method: &str, params: Value) -> Result<Value, Error> {
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        let reply: Value = serde_json::from_slice(&self.forward(body.to_string().into()).await?)?;
        match reply.get("result") {
            Some(result) if !result.is_null() => Ok(result.clone()),
            _ => Err(format!("{method}: {reply}").into()),
        }
    }

    /// The answer to one request, as the node would give it at `tip`.
    async fn answer(&self, body: Bytes) -> Result<Bytes, Error> {
        let request: Value = serde_json::from_slice(&body)?;
        let tip = self.tip.load(SeqCst);
        let id = request.get("id").cloned().unwrap_or(Value::Null);
        let ok = |result: Value| {
            Bytes::from(json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string())
        };
        let method = request
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or_default();
        match method {
            "getblockcount" => Ok(ok(json!(tip))),
            "getbestblockhash" => Ok(ok(self.call("getblockhash", json!([tip])).await?)),
            "getbestblockheightandhash" => {
                let hash = self.call("getblockhash", json!([tip])).await?;
                let hash = hash.as_str().ok_or("a block hash is a string")?;
                Ok(ok(json!({"height": tip, "hash": internal_order(hash)?})))
            }
            "getblockchaininfo" => {
                let mut info = self.call(method, json!([])).await?;
                let hash = self.call("getblockhash", json!([tip])).await?;
                let fields = info.as_object_mut().ok_or("an object")?;
                for field in ["blocks", "headers", "estimatedheight"] {
                    fields.insert(field.to_owned(), json!(tip));
                }
                fields.insert("bestblockhash".to_owned(), hash);
                Ok(ok(info))
            }
            "getrawmempool" => Ok(ok(json!([]))),
            _ => {
                let block = request.pointer("/params/0").and_then(height);
                match BY_BLOCK.contains(&method) && block.is_some_and(|block| block > tip) {
                    true => Ok(Bytes::from(
                        json!({"jsonrpc": "2.0", "id": id, "error":
                            {"code": -8, "message": "block height not in best chain"}})
                        .to_string(),
                    )),
                    false => self.forward(body).await,
                }
            }
        }
    }
}

/// The height a block parameter names; `None` for a hash.
fn height(param: &Value) -> Option<u64> {
    match param {
        Value::String(text) if text.len() < 10 => text.parse().ok(),
        Value::Number(number) => number.as_u64(),
        _ => None,
    }
}

/// A hash's bytes as `getbestblockheightandhash` lists them.
fn internal_order(hash: &str) -> Result<Vec<u8>, Error> {
    let digits = hash
        .chars()
        .map(|c| c.to_digit(16).and_then(|digit| u8::try_from(digit).ok()))
        .collect::<Option<Vec<u8>>>()
        .filter(|digits| digits.len() == 64)
        .ok_or_else(|| format!("not a block hash: {hash}"))?;
    Ok(digits
        .chunks(2)
        .rev()
        .map(|pair| pair.iter().fold(0, |byte, digit| byte << 4 | digit))
        .collect())
}

async fn rpc(State(replay): State<Arc<Replay>>, body: Bytes) -> Bytes {
    match replay.answer(body).await {
        Ok(answer) => answer,
        Err(error) => {
            eprintln!("replay: {error}");
            let message = format!("replay: {error}");
            Bytes::from(
                json!({"jsonrpc": "2.0", "id": null, "error": {"code": -1, "message": message}})
                    .to_string(),
            )
        }
    }
}

async fn go(State(replay): State<Arc<Replay>>) -> &'static str {
    tokio::spawn(async move {
        while replay.tip.load(SeqCst) < replay.end {
            replay.tip.fetch_add(1, SeqCst);
            tokio::time::sleep(replay.step).await;
        }
    });
    "moving\n"
}

async fn tip(State(replay): State<Arc<Replay>>) -> String {
    format!("{}\n", replay.tip.load(SeqCst))
}

#[tokio::main]
async fn main() -> Result<(), Error> {
    let args = Args::parse();
    let replay = Arc::new(Replay {
        node: format!("http://127.0.0.1:{}", args.node),
        http: reqwest::Client::new(),
        tip: AtomicU64::new(args.start),
        end: args.end,
        step: Duration::from_secs(1) / args.rate.get(),
    });
    let app = Router::new()
        .route("/", post(rpc))
        .route("/go", get(go))
        .route("/tip", get(tip))
        .layer(DefaultBodyLimit::disable())
        .with_state(replay);
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", args.listen)).await?;
    axum::serve(listener, app).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hash_is_listed_in_internal_order() {
        let hash = format!("{}0a1b", "00".repeat(30));
        let bytes = internal_order(&hash).expect("a hash");
        assert_eq!(bytes.len(), 32);
        assert_eq!(bytes[..3], [0x1b, 0x0a, 0x00]);
        assert!(internal_order("0a1b").is_err());
        assert!(internal_order(&"zz".repeat(32)).is_err());
    }

    #[test]
    fn a_block_parameter_is_a_height_or_a_hash() {
        assert_eq!(height(&json!("4680000")), Some(4_680_000));
        assert_eq!(height(&json!(7)), Some(7));
        assert_eq!(height(&json!("00".repeat(32))), None);
    }
}
