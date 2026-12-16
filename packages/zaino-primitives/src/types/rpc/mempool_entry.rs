//! A mempool transaction as the validator's verbose `getrawmempool` lists it.

use crate::types::{Height, TransactionId, Zatoshis};

/// One entry of the verbose mempool listing. Every field is the
/// validator's: its mempool, its clock, its dependency graph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MempoolEntryVerbose {
    /// The transaction's id.
    pub txid: TransactionId,
    /// Its serialized size, in bytes.
    pub size: u64,
    /// Its fee.
    pub fee: Zatoshis,
    /// Its fee with deltas for mining priority.
    pub modified_fee: Zatoshis,
    /// When it entered the mempool, in seconds since the Unix epoch.
    pub time: i64,
    /// The tip's height when it entered the mempool.
    pub height: Height,
    /// It and the mempool transactions that spend its outputs.
    pub descendant_count: u64,
    /// Their sizes, summed.
    pub descendant_size: u64,
    /// Their fees, summed.
    pub descendant_fees: Zatoshis,
    /// The mempool transactions whose outputs it spends.
    pub depends: Vec<TransactionId>,
}
