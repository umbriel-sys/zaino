//! Unspent transparent output.

use super::{CoinAddress, Height, OutputIndex, TransactionId, TransparentLock, Zatoshis};

/// An unspent transparent output, legacy or PQ.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Utxo {
    /// The address holding this output: the canonical lookup address for a
    /// PQ coin.
    pub address: CoinAddress,
    /// The transaction containing this output.
    pub txid: TransactionId,
    /// Output index within the transaction's outpoint space (legacy outputs
    /// first).
    pub output_index: OutputIndex,
    /// What the output is locked to.
    pub lock: TransparentLock,
    /// Value in zatoshis.
    pub satoshis: Zatoshis,
    /// Block height where this output was created.
    pub height: Height,
}
