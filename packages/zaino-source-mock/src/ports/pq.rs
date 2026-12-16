//! PQ coins (ZIP 273) of the served best chain, for the address ports.
//!
//! As the validators' drafts answer: a PQ coin is found under the canonical
//! lookup address of its scheme and commitment, has no script, and shares
//! its transaction's outpoint index space with the legacy outputs.
//! `getaddressdeltas`, `getspentinfo` and `getblockdeltas`, which no
//! validator serves, answer as Zaino's own indexes do: a PQ spend is indexed
//! by its position among the PQ inputs.

use std::collections::{BTreeSet, HashMap};

use zaino_primitives::types::{
    Height, Network, PqLock, PqLookupAddress, PqOutput, Transaction, TransactionId,
};

use super::ledger::Spender;
use crate::chain::Served;

/// Where a PQ coin was created.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PqCreated {
    pub(crate) output: PqOutput,
    pub(crate) height: Height,
    pub(crate) position: u32,
}

/// Every PQ coin of the served best chain and the PQ input that spent it.
pub(crate) struct PqLedger {
    pub(crate) coins: HashMap<(TransactionId, u32), PqCreated>,
    /// By spent outpoint; `input` is the position among the PQ inputs.
    pub(crate) spenders: HashMap<(TransactionId, u32), Spender>,
}

impl PqLedger {
    pub(crate) fn of(served: &Served<'_>) -> Self {
        let mut coins = HashMap::new();
        let mut spenders = HashMap::new();
        for block in served.best_chain() {
            let height = block.height();
            for (position, tx) in (0u32..).zip(block.block.transactions()) {
                for (index, output) in pq_outputs(tx) {
                    coins.insert(
                        (tx.txid, index),
                        PqCreated {
                            output,
                            height,
                            position,
                        },
                    );
                }
                for (input, spent) in (0u32..).zip(&tx.transparent.pq_inputs) {
                    spenders.insert(
                        (spent.prev_txid, spent.prev_index),
                        Spender {
                            txid: tx.txid,
                            input,
                            height,
                        },
                    );
                }
            }
        }
        Self { coins, spenders }
    }

    /// Whether `tx` pays or spends a coin under one of `wanted`.
    pub(crate) fn touches(
        &self,
        tx: &Transaction,
        wanted: &BTreeSet<String>,
        network: Network,
    ) -> bool {
        let named = |lock: PqLock| lookup(lock, network).is_some_and(|a| wanted.contains(&a));
        let credits = tx
            .transparent
            .pq_outputs
            .iter()
            .any(|output| named(output.lock));
        let debits = tx.transparent.pq_inputs.iter().any(|input| {
            self.coins
                .get(&(input.prev_txid, input.prev_index))
                .is_some_and(|created| named(created.output.lock))
        });
        credits || debits
    }
}

/// `tx`'s PQ outputs with their outpoint indices: after the legacy outputs.
pub(crate) fn pq_outputs(tx: &Transaction) -> impl Iterator<Item = (u32, PqOutput)> + '_ {
    tx.transparent.pq_coins()
}

/// The canonical lookup address of `lock`'s coins on `network`.
pub(crate) fn lookup_address(lock: PqLock, network: Network) -> Option<PqLookupAddress> {
    PqLookupAddress::from_key(lock.key(), network).ok()
}

/// [`lookup_address`] as its string.
pub(crate) fn lookup(lock: PqLock, network: Network) -> Option<String> {
    lookup_address(lock, network).map(|address| address.as_str().to_owned())
}

/// A requested string as a PQ lookup address of `network`, canonical;
/// `None` for anything else.
pub(crate) fn requested(address: &str, network: Network) -> Option<String> {
    PqLookupAddress::parse(address, network)
        .ok()
        .map(|address| address.as_str().to_owned())
}
