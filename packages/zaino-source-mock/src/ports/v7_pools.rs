//! What NU8 adds to the value pools: PQ coins in the transparent pool, the
//! coinbase bundles' lockbox deposits, and the value removed from
//! circulation.

use std::collections::HashMap;

use zaino_primitives::types::{Height, TransactionId};

use crate::chain::Served;
use crate::v7::{DEFERRED_LOCKBOX, FDLDF_LOCKBOX};
use crate::{Activations, Upgrade};

/// A value's chain total after a block, and that block's change to it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Pool {
    pub(crate) chain: i128,
    pub(crate) delta: i128,
}

/// The v7 part of the pools after the served best block at a height.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct V7Pools {
    /// Unspent PQ coins: part of the transparent pool (ZIP 273).
    pub(crate) pq: Pool,
    /// Deposits into the deferred lockbox, reported as `lockbox`.
    pub(crate) deferred: Pool,
    /// Deposits into the FDLDF lockbox, reported as `fdldf`.
    pub(crate) fdldf: Pool,
    /// Value removed from circulation: each v7 coinbase's fee contribution
    /// and each transaction's NSM delta.
    pub(crate) nsm: Pool,
    /// Whether NU8 is in force at the height: the `fdldf` pool and the NSM
    /// balance are reported from it.
    pub(crate) in_force: bool,
}

/// The v7 pools through the served best block at `through`.
pub(crate) fn v7_pools(served: &Served<'_>, through: Height) -> Result<V7Pools, String> {
    let mut created: HashMap<(TransactionId, u32), i128> = HashMap::new();
    let mut pools = V7Pools {
        in_force: Activations::of_upgrades(&served.facts().upgrades)
            .in_force(u32::from(through))
            .is_some_and(|upgrade| upgrade >= Upgrade::Nu8),
        ..V7Pools::default()
    };
    for block in served
        .best_chain()
        .take_while(|block| block.height() <= through)
    {
        let (mut pq, mut deferred, mut fdldf, mut nsm) = (0i128, 0i128, 0i128, 0i128);
        for tx in block.block.transactions() {
            let first = u32::try_from(tx.transparent.outputs.len()).unwrap_or(u32::MAX);
            for (index, output) in (first..).zip(&tx.transparent.pq_outputs) {
                let value = i128::from(u64::from(output.value));
                created.insert((tx.txid, index), value);
                pq += value;
            }
            for input in &tx.transparent.pq_inputs {
                let spent = created
                    .remove(&(input.prev_txid, input.prev_index))
                    .ok_or_else(|| format!("{} spends a PQ coin the chain lacks", tx.txid))?;
                pq -= spent;
            }
            let Some(v7) = &tx.v7 else { continue };
            nsm -= i128::from(v7.deltas.nsm.as_i64());
            let Some(coinbase) = &v7.coinbase else {
                continue;
            };
            let mut deposited = 0i128;
            for (id, value) in &coinbase.lockbox_deposits {
                let value = i128::from(u64::from(*value));
                deposited += value;
                match *id {
                    DEFERRED_LOCKBOX => deferred += value,
                    FDLDF_LOCKBOX => fdldf += value,
                    other => return Err(format!("{}: unassigned lockbox {other}", tx.txid)),
                }
            }
            // the coinbase delta is the subsidy less the deposits and the
            // fee contribution removed from circulation (ZIP 248)
            nsm += i128::from(u64::from(coinbase.block_subsidy))
                - deposited
                - i128::from(v7.deltas.coinbase.as_i64());
        }
        for (pool, delta) in [
            (&mut pools.pq, pq),
            (&mut pools.deferred, deferred),
            (&mut pools.fdldf, fdldf),
            (&mut pools.nsm, nsm),
        ] {
            pool.chain += delta;
            pool.delta = delta;
        }
    }
    Ok(pools)
}
