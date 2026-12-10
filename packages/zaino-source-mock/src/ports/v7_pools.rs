//! What the pools hold beyond the transactions' own value: PQ coins in the
//! transparent pool, the funding streams' lockbox deposits, and the value
//! removed from circulation.

use std::collections::HashMap;

use zaino_primitives::types::{Height, TransactionId};

use crate::chain::Served;
use crate::subsidy::Issuance;
use crate::Upgrade;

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
    /// Value removed from circulation: from NU7 each block's fee
    /// contribution, and each v7 transaction's NSM delta.
    pub(crate) nsm: Pool,
    /// Whether the NSM balance is monitored at the height.
    pub(crate) nsm_monitored: bool,
    /// Whether NU8 is in force at the height: the `fdldf` pool is reported
    /// from it.
    pub(crate) in_force: bool,
}

/// The v7 pools through the served best block at `through`.
pub(crate) fn v7_pools(served: &Served<'_>, through: Height) -> Result<V7Pools, String> {
    // every coin's value, legacy and PQ, by its outpoint
    let mut created: HashMap<(TransactionId, u32), i128> = HashMap::new();
    let schedule = served.facts().schedule();
    let mut pools = V7Pools {
        in_force: schedule.from(Upgrade::Nu8, u32::from(through)),
        // as zebrad: from the block before NU7
        nsm_monitored: schedule
            .since(Upgrade::Nu7)
            .is_some_and(|nu7| u32::from(through).saturating_add(1) >= nu7),
        ..V7Pools::default()
    };
    for block in served
        .best_chain()
        .take_while(|block| block.height() <= through)
    {
        let (mut pq, mut deferred, mut fdldf, mut nsm) = (0i128, 0i128, 0i128, 0i128);
        let mut fees = 0i128;
        for (position, tx) in block.block.transactions().iter().enumerate() {
            let mut paid = 0i128;
            for (index, coin) in tx.transparent.coins() {
                let value = i128::from(u64::from(coin.value()));
                created.insert((tx.txid, index), value);
                paid -= value;
            }
            for (_, output) in tx.transparent.pq_coins() {
                pq += i128::from(u64::from(output.value));
            }
            for input in &tx.transparent.inputs {
                paid += created
                    .remove(&(input.prev_txid, input.prev_index))
                    .ok_or_else(|| format!("{} spends an output the chain lacks", tx.txid))?;
            }
            for input in &tx.transparent.pq_inputs {
                let spent = created
                    .remove(&(input.prev_txid, input.prev_index))
                    .ok_or_else(|| format!("{} spends a PQ coin the chain lacks", tx.txid))?;
                pq -= spent;
                paid += spent;
            }
            if position > 0 {
                // what the transparent side leaves and the pools release
                fees += paid
                    + i128::from(tx.sapling.value_balance.as_i64())
                    + i128::from(tx.orchard.value_balance.as_i64())
                    + i128::from(tx.ironwood.value_balance.as_i64());
            }
            if let Some(v7) = &tx.v7 {
                nsm -= i128::from(v7.deltas.nsm.as_i64());
            }
        }
        let fees = u64::try_from(fees)
            .map_err(|_| format!("block {} pays fees of {fees}", block.height()))?;
        let height = u32::from(block.height());
        if height > 0 {
            // the funding streams' deposits, less NU6.1's disbursement; from
            // NU7 six tenths of the fees leave circulation (ZIP 235)
            let issuance = Issuance::at(&schedule, height, fees).map_err(|e| e.to_string())?;
            deferred += i128::from(issuance.deferred) - i128::from(issuance.disbursement);
            fdldf += i128::from(issuance.fdldf);
            nsm += i128::from(issuance.nsm_contribution);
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
