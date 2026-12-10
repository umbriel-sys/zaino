//! One deterministic fake validator for every crate's tests (D-87).
//!
//! [`MockChain`] implements every `zaino-source` port over one chain: the
//! best chain by height, every block ever known by hash (displaced blocks
//! stay known, off the best chain), a mempool, and a served ("mined") tip.
//! A test drives it through its clone: [`MockChain::extend`],
//! [`MockChain::reorg`], [`MockChain::mine`], armed failures
//! ([`MockChain::fail_next`], [`MockChain::fail_ports`]), and reads what the
//! code under test asked ([`MockChain::call_log`]) and how many calls it had
//! in flight at once ([`MockChain::peak_in_flight`]).
//!
//! Chains come from [`ChainBuilder`]: synthetic, deterministic, any shape,
//! every block real consensus bytes on one upgrade schedule ([`Activations`]).
// A test fixture: the builder panics on a spec no chain can hold, by design,
// so the no-panic lints are not set; no result is discarded.
#![cfg_attr(not(test), deny(clippy::let_underscore_must_use, let_underscore_drop))]

mod block;
mod builder;
mod chain;
pub mod contract;
mod encode;
mod ports;
mod schedule;
mod subsidy;
mod tree;
mod v7;

pub use block::{MockBlock, PoolTrees, RawBlock, Spendable};
pub use builder::{
    legacy_tree, next_block, p2pkh, BlockSpec, ChainBuilder, ACTIONS_PER_BLOCK, COINBASE_MATURITY,
    FAN, MINER_SCRIPT, RECIPIENT_SCRIPT, SAPLING_PER_BLOCK,
};
pub use chain::{Call, CallArg, Mempool, MockChain, NodeFacts};
pub use schedule::{
    Activations, LockboxStreams, ScheduleError, Upgrade, LOCKBOX_DISBURSEMENT,
    LOCKBOX_DISBURSEMENT_ADDRESS,
};
pub use subsidy::SubsidyError;
pub use v7::{undefined_pq_pair_transaction, DEFERRED_LOCKBOX, FDLDF_LOCKBOX};

/// The address a standard script pays, encoded for `network` (`None` for a
/// non-standard script), as the address ports match it.
pub fn address_of(script: &[u8], network: zaino_primitives::types::Network) -> Option<String> {
    ports::address_of(script, network)
}

#[cfg(test)]
mod subsidy_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod v7_tests;
