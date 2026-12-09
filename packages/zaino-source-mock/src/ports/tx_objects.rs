//! Transaction objects of `getblock` and `getrawtransaction`, from
//! `zaino-encoding`'s renderer: the object an adapter reading the validator
//! holds, for every transaction version. zebra-rpc's own builder is kept as
//! the test oracle for v1–v6 ([`zebrad_object`]).

use std::sync::Arc;

use zaino_encoding::{render_transaction, Placement, Prevout};
use zaino_primitives::types::{
    rpc::TransactionVerbose, BlockConfirmations, BlockVerbosity, Network,
};
use zaino_source::QueryError;
use zebra_chain::serialization::ZcashDeserializeInto as _;

use super::fault;
use super::ledger::Ledger;
use crate::chain::Served;
use crate::MockBlock;

/// The block's transaction objects at `verbosity` (2 or 3).
pub(crate) fn transaction_objects<E: std::fmt::Debug + std::fmt::Display>(
    served: &Served<'_>,
    block: &MockBlock,
    verbosity: BlockVerbosity,
    confirmations: BlockConfirmations,
) -> Result<Vec<TransactionVerbose>, QueryError<E>> {
    let raw = block.raw.as_ref().ok_or_else(|| {
        fault(format!(
            "block {} was built without its bytes",
            block.height()
        ))
    })?;
    let header = &block.block.header;
    let time = i64::from(header.time);
    let placement = match served.is_best(block.hash()) {
        true => Placement::BestChain {
            height: block.height(),
            confirmations,
            block_hash: block.hash(),
            time,
        },
        false => Placement::SideChain {
            block_hash: block.hash(),
            time: Some(time),
        },
    };
    let ledger = match verbosity {
        BlockVerbosity::TransactionsWithPrevouts => Some(Ledger::of(served)),
        BlockVerbosity::TransactionIds | BlockVerbosity::Transactions => None,
    };
    let network = served.facts().network;
    raw.transactions
        .iter()
        .zip(block.block.transactions())
        .map(|(bytes, tx)| {
            let prevouts = ledger
                .as_ref()
                .map(|ledger| prevouts(ledger, bytes))
                .transpose()?;
            render_transaction(bytes, placement, prevouts.as_deref(), network)
                .map_err(|error| fault(format!("transaction {}: {error}", tx.txid)))
        })
        .collect()
}

/// The output each legacy input of `bytes` spends, where the served best
/// chain holds it, as zebrad's `SpentOutputs` answers them.
fn prevouts<E: std::fmt::Debug + std::fmt::Display>(
    ledger: &Ledger,
    bytes: &[u8],
) -> Result<Vec<Option<Prevout>>, QueryError<E>> {
    let raw = zaino_encoding::raw::RawTransaction::parse(bytes)
        .map_err(|error| fault(format!("transaction bytes: {error}")))?;
    Ok(raw
        .inputs
        .iter()
        .map(|input| {
            let key = (input.prev_txid.into(), input.prev_index);
            ledger.outputs.get(&key).map(|created| Prevout {
                output: created.output.clone(),
                height: created.height,
                coinbase: created.coinbase,
            })
        })
        .collect())
}

/// The object of verbose `getrawtransaction` for `txid`: placed by its
/// best-chain `block`, named by a side-chain one, or unplaced in the mempool.
pub(crate) fn transaction_object<E: std::fmt::Debug + std::fmt::Display>(
    served: &Served<'_>,
    txid: zaino_primitives::types::TransactionId,
    bytes: &[u8],
    block: Option<&MockBlock>,
) -> Result<TransactionVerbose, QueryError<E>> {
    let best = block.filter(|block| served.is_best(block.hash()));
    let placement = match (block, best, served.tip()) {
        (_, Some(block), Some(tip)) => Placement::BestChain {
            height: block.height(),
            confirmations: BlockConfirmations::of_best_chain_block(block.height(), tip.height()),
            block_hash: block.hash(),
            time: i64::from(block.block.header.time),
        },
        // zebrad's `getrawtransaction` writes no time for a side-chain block
        (Some(block), _, _) => Placement::SideChain {
            block_hash: block.hash(),
            time: None,
        },
        (None, _, _) => Placement::Mempool,
    };
    render_transaction(bytes, placement, None, served.facts().network)
        .map_err(|error| fault(format!("transaction {txid}: {error}")))
}

/// The object zebrad's `getrawtransaction` builds for `txid`: the oracle
/// for v1–v6. zebra 7.3.0 parses no v7 transaction.
pub(crate) fn zebrad_object<E: std::fmt::Debug + std::fmt::Display>(
    served: &Served<'_>,
    txid: zaino_primitives::types::TransactionId,
    bytes: &[u8],
    block: Option<&MockBlock>,
) -> Result<zebra_rpc::client::TransactionObject, QueryError<E>> {
    let transaction: zebra_chain::transaction::Transaction = bytes
        .zcash_deserialize_into()
        .map_err(|error| fault(format!("transaction bytes: {error}")))?;
    let network = zebra_network(served)?;
    let hash = block.map(|block| zebra_chain::block::Hash(block.hash().into()));
    let best = block.filter(|block| served.is_best(block.hash()));
    let (height, confirmations, time) = match (best, served.tip()) {
        (Some(block), Some(tip)) => {
            let depth = u32::from(tip.height()).saturating_sub(u32::from(block.height()));
            let time = chrono::DateTime::from_timestamp(i64::from(block.block.header.time), 0)
                .ok_or_else(|| fault(format!("block {} has no valid time", block.height())))?;
            (
                Some(zebra_chain::block::Height(u32::from(block.height()))),
                Some(i64::from(depth).saturating_add(1)),
                Some(time),
            )
        }
        _ => (None, None, None),
    };
    Ok(zebra_rpc::client::TransactionObject::from_transaction(
        Arc::new(transaction),
        height,
        confirmations,
        &network,
        time,
        hash,
        Some(best.is_some()),
        zebra_chain::transaction::Hash(txid.into()),
    ))
}

/// zebra's network for the served chain's schedule.
pub(super) fn zebra_network<E: std::fmt::Debug + std::fmt::Display>(
    served: &Served<'_>,
) -> Result<zebra_chain::parameters::Network, QueryError<E>> {
    let facts = served.facts();
    Ok(match facts.network {
        Network::Mainnet => zebra_chain::parameters::Network::Mainnet,
        // the builder reads the network for address encoding, which a
        // configured testnet shares with the public one
        Network::PubTestnet | Network::ConfiguredTestnet => {
            zebra_chain::parameters::Network::new_default_testnet()
        }
        Network::Regtest => crate::Activations::of_upgrades(&facts.upgrades)
            .activation_heights()
            .to_regtest_network(),
    })
}
