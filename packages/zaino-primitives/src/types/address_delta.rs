//! Transparent address balance delta.

use super::{CoinAddress, Height, OutputIndex, SignedZatoshis, TransactionId};

/// A single balance change for a transparent address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddressDelta {
    /// Change in zatoshis (negative for spends, positive for receives).
    pub satoshis: SignedZatoshis,
    /// The transaction that caused this delta.
    pub txid: TransactionId,
    /// Input or output index within the transaction. For a PQ address a
    /// receive's is the shared outpoint index and a spend's the position in
    /// the PQ input list.
    pub index: OutputIndex,
    /// Block height where this delta occurred.
    pub height: Height,
    /// The address affected.
    pub address: CoinAddress,
    /// Zero-based position of the transaction within its containing block.
    ///
    /// `None` when the source cannot supply it. the legacy full node documents
    /// `getaddressdeltas` as ordered by `(height, blockindex, index)`, so a
    /// source that knows this can be sorted correctly and one that does not
    /// cannot — modelling it as optional keeps that distinction visible instead
    /// of silently substituting iteration order.
    pub block_index: Option<u32>,
}
