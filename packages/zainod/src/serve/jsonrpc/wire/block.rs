//! The `getblock` response: the serialized block's hex, or the block object
//! with zebrad's field names and encodings.

use serde_json::{json, Map, Value};
use zaino_primitives::types::{
    rpc::{
        CoinbaseVerbose, InputVerbose, JoinSplitVerbose, OrchardVerbose, OutputVerbose,
        PqInputVerbose, PqOutputVerbose, PrevoutVerbose, SaplingOutputVerbose, SaplingSpendVerbose,
        ScriptPubKey, TransactionVerbose, ValuePoolDeltaVerbose,
    },
    BlockTransactions, BlockVerbose, SignedZatoshis, ValuePoolBalance,
};

use super::{display_hex as display, zats_to_zec as zec};

/// A verbose block is missing a field the served object requires.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the validator's getblock omits {0}")]
pub struct GetBlockWireError(&'static str);

type Result<T> = core::result::Result<T, GetBlockWireError>;

/// The `getblock` response.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(transparent)]
pub struct GetBlockWire(Value);

impl GetBlockWire {
    /// Verbosity 0: the serialized block as hex.
    pub fn raw_from_domain(bytes: &[u8]) -> Self {
        Self(Value::String(hex::encode(bytes)))
    }

    /// Verbosity 1 to 3: the block object.
    pub fn object_from_domain(block: &BlockVerbose) -> Result<Self> {
        block_object(block).map(Self)
    }
}

/// The `getrawtransaction` response.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(transparent)]
pub struct RawTransactionWire(Value);

impl RawTransactionWire {
    /// Verbose 0: the serialized transaction as hex.
    pub fn raw_from_domain(bytes: &[u8]) -> Self {
        Self(Value::String(hex::encode(bytes)))
    }

    /// Verbose: the transaction object, as `getblock` lists it.
    pub fn object_from_domain(tx: &TransactionVerbose) -> Result<Self> {
        transaction(tx).map(Self)
    }
}

fn block_object(block: &BlockVerbose) -> Result<Value> {
    let tx = match &block.transactions {
        BlockTransactions::Ids(ids) => ids
            .iter()
            .map(|id| Value::String(display(<[u8; 32]>::from(*id))))
            .collect::<Vec<_>>(),
        BlockTransactions::Objects(objects) => objects
            .iter()
            .map(transaction)
            .collect::<Result<Vec<_>>>()?,
    };
    let mut object = Map::new();
    object.insert("hash".into(), display(block.hash.into()).into());
    object.insert(
        "confirmations".into(),
        block.confirmations.to_rpc_i64().into(),
    );
    insert_some(&mut object, "size", block.size.map(Value::from));
    object.insert("height".into(), u32::from(block.height).into());
    object.insert("version".into(), block.version.into());
    object.insert(
        "merkleroot".into(),
        display(block.merkle_root.into()).into(),
    );
    let header = zaino_primitives::types::rpc::HeaderDisplay::new(
        block.block_commitments,
        block.final_sapling_root,
        block.nonce,
    );
    insert_some(
        &mut object,
        "blockcommitments",
        header
            .block_commitments
            .map(|commitments| hex::encode(commitments).into()),
    );
    object.insert(
        "finalsaplingroot".into(),
        hex::encode(header.final_sapling_root).into(),
    );
    insert_some(
        &mut object,
        "finalorchardroot",
        block
            .final_orchard_root
            .map(|root| hex::encode(<[u8; 32]>::from(root)).into()),
    );
    object.insert("nTx".into(), tx.len().into());
    object.insert("tx".into(), tx.into());
    object.insert("time".into(), block.time.into());
    object.insert("nonce".into(), hex::encode(header.nonce).into());
    object.insert("solution".into(), hex::encode(&block.solution).into());
    object.insert(
        "bits".into(),
        format!("{:08x}", block.bits.as_bits()).into(),
    );
    object.insert("difficulty".into(), block.difficulty.into());
    insert_some(
        &mut object,
        "chainSupply",
        block.chain_supply.as_ref().map(balance),
    );
    if !block.value_pools.is_empty() {
        object.insert(
            "valuePools".into(),
            block
                .value_pools
                .iter()
                .map(balance)
                .collect::<Vec<_>>()
                .into(),
        );
    }
    insert_some(
        &mut object,
        "nsmValueBalance",
        block.nsm_value_balance.as_ref().map(balance),
    );
    // the pools the validator listed: zebrad leaves out an empty tree,
    // Zakura lists Ironwood's from its activation
    let trees: Map<String, Value> = [
        ("sapling", block.tree_sizes.sapling),
        ("orchard", block.tree_sizes.orchard),
        ("ironwood", block.tree_sizes.ironwood),
    ]
    .into_iter()
    .filter_map(|(pool, size)| Some((pool.to_owned(), json!({ "size": u64::from(size?) }))))
    .collect();
    object.insert("trees".into(), trees.into());
    insert_some(
        &mut object,
        "previousblockhash",
        block
            .previous_block_hash
            .map(|hash| display(hash.into()).into()),
    );
    insert_some(
        &mut object,
        "nextblockhash",
        block
            .next_block_hash
            .map(|hash| display(hash.into()).into()),
    );
    Ok(Value::Object(object))
}

fn transaction(tx: &TransactionVerbose) -> Result<Value> {
    let mut object = Map::new();
    insert_some(
        &mut object,
        "in_active_chain",
        tx.in_active_chain.map(Value::from),
    );
    object.insert("hex".into(), hex::encode(&tx.hex).into());
    // as zebrad: in a side-chain block, height -1 and 0 confirmations
    let side_chain = tx.block_hash.is_some() && tx.in_active_chain != Some(true);
    insert_some(
        &mut object,
        "height",
        tx.height
            .map(|height| u32::from(height).into())
            .or_else(|| side_chain.then(|| Value::from(-1))),
    );
    insert_some(
        &mut object,
        "confirmations",
        tx.confirmations
            .map(|confirmations| confirmations.to_rpc_i64().into())
            .or_else(|| side_chain.then(|| Value::from(0))),
    );
    insert_some(&mut object, "fee", tx.fee.map(|fee| zec(fee).into()));
    object.insert(
        "vin".into(),
        tx.inputs
            .iter()
            .map(input)
            .collect::<Result<Vec<_>>>()?
            .into(),
    );
    object.insert(
        "vout".into(),
        tx.outputs
            .iter()
            .map(output)
            .collect::<Result<Vec<_>>>()?
            .into(),
    );
    object.insert(
        "vShieldedSpend".into(),
        tx.sapling_spends
            .iter()
            .map(sapling_spend)
            .collect::<Vec<_>>()
            .into(),
    );
    object.insert(
        "vShieldedOutput".into(),
        tx.sapling_outputs
            .iter()
            .map(sapling_output)
            .collect::<Vec<_>>()
            .into(),
    );
    object.insert(
        "vjoinsplit".into(),
        tx.joinsplits
            .iter()
            .map(joinsplit)
            .collect::<Vec<_>>()
            .into(),
    );
    insert_some(&mut object, "bindingSig", tx.binding_sig.map(hex_value));
    insert_some(
        &mut object,
        "joinSplitPubKey",
        tx.joinsplit_pub_key.map(hex_value),
    );
    insert_some(&mut object, "joinSplitSig", tx.joinsplit_sig.map(hex_value));
    insert_some(&mut object, "orchard", tx.orchard.as_ref().map(orchard));
    insert_some(&mut object, "ironwood", tx.ironwood.as_ref().map(orchard));
    // as the validators: both PQ lists omitted when empty; the deltas
    // present for every v7 transaction, empty or not
    if !tx.pq_inputs.is_empty() {
        let inputs: Vec<Value> = tx.pq_inputs.iter().map(pq_input).collect();
        object.insert("pqvin".into(), inputs.into());
    }
    if !tx.pq_outputs.is_empty() {
        let outputs: Vec<Value> = tx.pq_outputs.iter().map(pq_output).collect();
        object.insert("pqvout".into(), outputs.into());
    }
    insert_some(
        &mut object,
        "valuePoolDeltas",
        tx.value_pool_deltas.as_ref().map(|deltas| {
            deltas
                .iter()
                .map(value_pool_delta)
                .collect::<Vec<_>>()
                .into()
        }),
    );
    insert_some(&mut object, "coinbase", tx.coinbase.as_ref().map(coinbase));
    if let Some(balance) = tx.value_balance {
        object.insert("valueBalance".into(), signed_zec(balance).into());
        object.insert("valueBalanceZat".into(), i64::from(balance).into());
    }
    insert_some(&mut object, "size", tx.size.map(Value::from));
    insert_some(&mut object, "time", tx.time.map(Value::from));
    object.insert("txid".into(), display(tx.txid.into()).into());
    insert_some(&mut object, "authdigest", tx.auth_digest.map(hex_value));
    object.insert("overwintered".into(), tx.overwintered.into());
    object.insert("version".into(), tx.version.into());
    insert_some(
        &mut object,
        "versiongroupid",
        tx.version_group_id.as_ref().map(hex_value),
    );
    object.insert("locktime".into(), tx.lock_time.into());
    insert_some(
        &mut object,
        "expiryheight",
        tx.expiry_height.map(|height| u32::from(height).into()),
    );
    insert_some(
        &mut object,
        "blockhash",
        tx.block_hash.map(|hash| display(hash.into()).into()),
    );
    insert_some(&mut object, "blocktime", tx.block_time.map(Value::from));
    Ok(Value::Object(object))
}

fn input(input: &InputVerbose) -> Result<Value> {
    Ok(match input {
        InputVerbose::Coinbase { coinbase, sequence } => {
            json!({ "coinbase": hex::encode(coinbase), "sequence": sequence })
        }
        InputVerbose::Spend {
            txid,
            vout,
            script_sig_asm,
            script_sig,
            sequence,
            value,
            address,
            prevout,
        } => {
            let mut object = Map::new();
            object.insert("txid".into(), display((*txid).into()).into());
            object.insert("vout".into(), (*vout).into());
            object.insert(
                "scriptSig".into(),
                json!({ "asm": script_sig_asm, "hex": hex::encode(script_sig) }),
            );
            object.insert("sequence".into(), (*sequence).into());
            if let Some(value) = value {
                object.insert("value".into(), zec(*value).into());
                object.insert("valueSat".into(), value.as_u64().into());
            }
            insert_some(
                &mut object,
                "address",
                address.as_ref().map(|address| address.to_string().into()),
            );
            insert_some(
                &mut object,
                "prevout",
                prevout.as_deref().map(self::prevout).transpose()?,
            );
            Value::Object(object)
        }
    })
}

/// A `pqvin` entry (ZIP 273): its script has no disassembly.
fn pq_input(input: &PqInputVerbose) -> Value {
    let mut object = json!({
        "txid": display(input.txid.into()),
        "vout": input.vout,
        "scriptSig": { "hex": hex::encode(&input.script_sig) },
        "sequence": input.sequence,
    });
    if let (Some(prevout), Value::Object(object)) = (&input.prevout, &mut object) {
        object.insert(
            "prevout".to_owned(),
            json!({
                "generated": prevout.generated,
                "height": u32::from(prevout.height),
                "value": zec(prevout.value),
                "parameterSet": prevout.parameter_set,
                "format": prevout.format,
                "scheme": prevout.scheme,
                "commitment": hex::encode(prevout.commitment),
            }),
        );
    }
    object
}

/// A `pqvout` entry (ZIP 273).
fn pq_output(output: &PqOutputVerbose) -> Value {
    json!({
        "value": zec(output.value),
        "valueZat": output.value.as_u64(),
        "n": output.n,
        "parameterSet": output.parameter_set,
        "format": output.format,
        "scheme": output.scheme,
        "commitment": hex::encode(output.commitment),
    })
}

/// A `valuePoolDeltas` entry (ZIP 248).
fn value_pool_delta(delta: &ValuePoolDeltaVerbose) -> Value {
    json!({
        "bundleType": delta.bundle_type,
        "bundleVariant": delta.bundle_variant,
        "value": signed_zec(delta.value),
        "valueZat": i64::from(delta.value),
    })
}

/// A v7 coinbase bundle (ZIP 248).
fn coinbase(bundle: &CoinbaseVerbose) -> Value {
    let deposits: Vec<Value> = bundle
        .lockbox_deposits
        .iter()
        .map(|deposit| {
            json!({
                "lockboxId": deposit.lockbox_id,
                "value": zec(deposit.value),
                "valueZat": deposit.value.as_u64(),
            })
        })
        .collect();
    let mut object = Map::new();
    object.insert("blockHeight".into(), bundle.block_height.into());
    object.insert("blockSubsidy".into(), zec(bundle.block_subsidy).into());
    object.insert(
        "blockSubsidyZat".into(),
        bundle.block_subsidy.as_u64().into(),
    );
    object.insert("lockboxDeposits".into(), deposits.into());
    object.insert("coinbaseData".into(), hex_value(&bundle.coinbase_data));
    if let Some(poll) = &bundle.miner_poll {
        let signals: Vec<Value> = poll
            .signals
            .iter()
            .map(|signal| {
                json!({
                    "signalCode": signal.signal_code,
                    "levelOfSupport": signal.level_of_support,
                })
            })
            .collect();
        object.insert(
            "minerPoll".into(),
            json!({ "pollDigest": hex::encode(poll.poll_digest), "signals": signals }),
        );
    }
    Value::Object(object)
}

fn prevout(prevout: &PrevoutVerbose) -> Result<Value> {
    Ok(json!({
        "generated": prevout.generated,
        "height": u32::from(prevout.height),
        "value": zec(prevout.value),
        "scriptPubKey": script_pub_key(&prevout.script_pub_key)?,
    }))
}

fn output(output: &OutputVerbose) -> Result<Value> {
    Ok(json!({
        "value": zec(output.value),
        "valueZat": output.value.as_u64(),
        "n": output.n,
        "scriptPubKey": script_pub_key(&output.script_pub_key)?,
    }))
}

fn script_pub_key(script: &ScriptPubKey) -> Result<Value> {
    let mut object = Map::new();
    object.insert(
        "asm".into(),
        script
            .asm
            .clone()
            .ok_or(GetBlockWireError("a scriptPubKey's asm"))?
            .into(),
    );
    object.insert("hex".into(), hex::encode(script.script.as_bytes()).into());
    insert_some(
        &mut object,
        "reqSigs",
        script.required_signatures.map(Value::from),
    );
    object.insert(
        "type".into(),
        script
            .script_type
            .clone()
            .ok_or(GetBlockWireError("a scriptPubKey's type"))?
            .into(),
    );
    if !script.addresses.is_empty() {
        object.insert(
            "addresses".into(),
            script
                .addresses
                .iter()
                .map(|address| Value::String(address.to_string()))
                .collect::<Vec<_>>()
                .into(),
        );
    }
    Ok(Value::Object(object))
}

fn sapling_spend(spend: &SaplingSpendVerbose) -> Value {
    json!({
        "cv": hex::encode(spend.cv),
        "anchor": hex::encode(spend.anchor),
        "nullifier": hex::encode(spend.nullifier),
        "rk": hex::encode(spend.rk),
        "proof": hex::encode(&spend.proof),
        "spendAuthSig": hex::encode(&spend.spend_auth_sig),
    })
}

fn sapling_output(output: &SaplingOutputVerbose) -> Value {
    json!({
        "cv": hex::encode(output.cv),
        "cmu": hex::encode(output.cmu),
        "ephemeralKey": hex::encode(output.ephemeral_key),
        "encCiphertext": hex::encode(&output.enc_ciphertext),
        "outCiphertext": hex::encode(&output.out_ciphertext),
        "proof": hex::encode(&output.proof),
    })
}

fn joinsplit(joinsplit: &JoinSplitVerbose) -> Value {
    json!({
        "vpub_old": zec(joinsplit.vpub_old),
        "vpub_oldZat": joinsplit.vpub_old.as_u64(),
        "vpub_new": zec(joinsplit.vpub_new),
        "vpub_newZat": joinsplit.vpub_new.as_u64(),
        "anchor": hex::encode(joinsplit.anchor),
        "nullifiers": joinsplit.nullifiers.iter().map(hex::encode).collect::<Vec<_>>(),
        "commitments": joinsplit.commitments.iter().map(hex::encode).collect::<Vec<_>>(),
        "onetimePubKey": hex::encode(joinsplit.one_time_pub_key),
        "randomSeed": hex::encode(joinsplit.random_seed),
        "macs": joinsplit.macs.iter().map(hex::encode).collect::<Vec<_>>(),
        "proof": hex::encode(&joinsplit.proof),
        "ciphertexts": joinsplit.ciphertexts.iter().map(hex::encode).collect::<Vec<_>>(),
    })
}

fn orchard(bundle: &OrchardVerbose) -> Value {
    let mut object = Map::new();
    object.insert(
        "actions".into(),
        bundle
            .actions
            .iter()
            .map(|action| {
                json!({
                    "cv": hex::encode(action.cv),
                    "nullifier": hex::encode(action.nullifier),
                    "rk": hex::encode(action.rk),
                    "cmx": hex::encode(action.cmx),
                    "ephemeralKey": hex::encode(action.ephemeral_key),
                    "encCiphertext": hex::encode(&action.enc_ciphertext),
                    "spendAuthSig": hex::encode(&action.spend_auth_sig),
                    "outCiphertext": hex::encode(&action.out_ciphertext),
                })
            })
            .collect::<Vec<_>>()
            .into(),
    );
    object.insert(
        "valueBalance".into(),
        signed_zec(bundle.value_balance).into(),
    );
    object.insert(
        "valueBalanceZat".into(),
        i64::from(bundle.value_balance).into(),
    );
    insert_some(
        &mut object,
        "flags",
        bundle.flags.map(|flags| {
            json!({ "enableOutputs": flags.enable_outputs, "enableSpends": flags.enable_spends })
        }),
    );
    insert_some(&mut object, "anchor", bundle.anchor.map(hex_value));
    insert_some(&mut object, "proof", bundle.proof.as_ref().map(hex_value));
    insert_some(&mut object, "bindingSig", bundle.binding_sig.map(hex_value));
    Value::Object(object)
}

fn balance(pool: &ValuePoolBalance) -> Value {
    let mut object = Map::new();
    if !pool.id.is_empty() {
        object.insert("id".into(), pool.id.clone().into());
    }
    object.insert("chainValue".into(), zec(pool.chain_value).into());
    object.insert("chainValueZat".into(), pool.chain_value.as_u64().into());
    object.insert("monitored".into(), pool.monitored.into());
    if let Some(delta) = pool.value_delta {
        object.insert("valueDelta".into(), signed_zec(delta).into());
        object.insert("valueDeltaZat".into(), i64::from(delta).into());
    }
    Value::Object(object)
}

/// An optional field: omitted when absent, as zebrad serves it.
fn insert_some(object: &mut Map<String, Value>, key: &str, value: Option<Value>) {
    if let Some(value) = value {
        object.insert(key.to_owned(), value);
    }
}

fn hex_value(bytes: impl AsRef<[u8]>) -> Value {
    Value::String(hex::encode(bytes))
}

#[allow(clippy::cast_precision_loss)]
fn signed_zec(value: SignedZatoshis) -> f64 {
    i64::from(value) as f64 / 100_000_000.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use zaino_primitives::types::{rpc::PqPrevoutVerbose, Height, Zatoshis};

    /// A `pqvin` entry carries the spent PQ output at verbosity 3, shaped as
    /// zebra's draft (`06e4fa33`) serves it, and has none below it.
    #[test]
    fn a_pq_input_carries_its_prevout() {
        let input = |prevout| PqInputVerbose {
            txid: [0x22; 32].into(),
            vout: 1,
            script_sig: vec![0xab],
            sequence: 7,
            prevout,
        };
        let spent = PqPrevoutVerbose {
            generated: false,
            height: Height::try_from(108).expect("in range"),
            value: Zatoshis::new(100_000_000).expect("in range"),
            parameter_set: "bonsai".into(),
            format: 0,
            scheme: 1,
            commitment: [0x33; 32],
        };
        assert_eq!(
            pq_input(&input(Some(Box::new(spent))))["prevout"],
            json!({
                "commitment": "33".repeat(32), "format": 0, "generated": false,
                "height": 108, "parameterSet": "bonsai", "scheme": 1, "value": 1.0,
            })
        );
        assert!(pq_input(&input(None)).get("prevout").is_none());
    }
}
