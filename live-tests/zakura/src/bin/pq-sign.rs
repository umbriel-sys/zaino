//! The live-test signer from the command line, for runs by hand against a
//! regtest node whose coinbases pay the `OP_TRUE` address.
//!
//! ```text
//! pq-sign address <seed>
//! pq-sign fund  <seed> <txid> <index> <coin zatoshis> <pq zatoshis>
//! pq-sign spend <seed> <txid> <index> <coin zatoshis>
//! ```
//!
//! `<txid>` is as JSON-RPC displays it. `fund` spends an `OP_TRUE` output
//! into a PQ coin of the seed's key; `spend` spends such a coin back. Each
//! prints the transaction's id, fee and hex for `sendrawtransaction`.

#![allow(clippy::print_stdout)]

use anyhow::{bail, ensure, Context, Result};
use zakura::{Built, Coin, PqSigner};

fn coin(txid: &str, index: &str, value: &str) -> Result<Coin> {
    let displayed = hex::decode(txid).context("the txid is hex")?;
    ensure!(displayed.len() == 32, "a txid is 32 bytes");
    let mut wire = [0u8; 32];
    wire.copy_from_slice(&displayed);
    wire.reverse();
    Ok(Coin {
        txid: wire,
        index: index.parse().context("the output index")?,
        value: value.parse().context("the coin's value in zatoshis")?,
    })
}

fn print(built: &Built) {
    let line = serde_json::json!({
        "txid": built.txid_hex(),
        "fee": built.fee,
        "hex": hex::encode(&built.bytes),
    });
    println!("{line}");
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let signer = |seed: &str| -> Result<PqSigner> {
        Ok(PqSigner::from_seed(
            seed.parse().context("the seed, 0 to 255")?,
        ))
    };
    match args.as_slice() {
        ["address", seed] => {
            let signer = signer(seed)?;
            let line = serde_json::json!({
                "address": signer.lookup_address()?.as_str(),
                "commitment": hex::encode(signer.commitment()),
                "miner": zaino_testutils::zakurad::op_true_address()?,
            });
            println!("{line}");
        }
        ["fund", seed, txid, index, value, pq_value] => {
            let pq_value = pq_value.parse().context("the PQ coin's value")?;
            print(&signer(seed)?.fund(coin(txid, index, value)?, pq_value)?);
        }
        ["spend", seed, txid, index, value] => {
            print(&signer(seed)?.spend(coin(txid, index, value)?)?);
        }
        _ => bail!("usage: pq-sign address|fund|spend ... (see the file's header)"),
    }
    Ok(())
}
