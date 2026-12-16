//! `address_history`: I-10 over the window. Every spend is resolved, inside
//! the window by the head itself and below the root through `PrevoutSource`,
//! so the window's effects name the address and value of what each spend
//! removed.

use std::num::NonZeroUsize;

use zaino_chain_head::transparent::{
    ChainHeadAddressEffects, LocatedTransparentOutput, LocatedTransparentSpend,
    TransparentHistoryQuery,
};
use zaino_chain_head::ChainHeadError;
use zaino_indexes::address_history::{self, AddressEvent, AddressHistory as Index, EventKind};
use zaino_persistence::Overlay;
use zaino_primitives::types::{BlockRef, CoinKey, Height, Outpoint, TransparentCoin, TxIndex};

use super::folded::Folded;
use super::transactions::Transactions;
use super::{below, inputs, Enabled, Failure};
use crate::snapshot::PersistentSnapshot;

pub(super) const NAME: &str = "address_history";

/// Bytes per chunk of an events scan.
const CHUNK_BYTES: NonZeroUsize = match NonZeroUsize::new(64 * 1024) {
    Some(bytes) => bytes,
    None => NonZeroUsize::MIN,
};

#[derive(Debug, Clone)]
pub(crate) struct AddressHistory {
    pub(super) folded: Folded<Index>,
}

impl AddressHistory {
    pub(crate) fn retain(&mut self, graph: &PersistentSnapshot) {
        self.folded.retain(graph);
    }

    /// The fold itself.
    #[cfg(test)]
    pub(crate) fn folded(&self) -> &Folded<Index> {
        &self.folded
    }

    /// What the window did for `query`'s addresses, within its range and
    /// above the root; refused past the query's row limit.
    pub(crate) fn address_effects(
        &self,
        graph: &PersistentSnapshot,
        query: &TransparentHistoryQuery,
    ) -> Result<ChainHeadAddressEffects, ChainHeadError> {
        let mut effects = ChainHeadAddressEffects::default();
        // a missing view fails the read whatever is asked of it
        self.view(graph)?;
        for address in &query.addresses {
            let more = self.each_event(graph, *address, (query.start, query.end), |event| {
                if effects.outputs.len().saturating_add(effects.spends.len()) >= query.limit {
                    return Err(ChainHeadError::TooManyRows { limit: query.limit });
                }
                join(graph, *address, event, &mut effects)?;
                Ok(true)
            });
            more?;
        }
        Ok(effects)
    }

    /// What the window did for `address` at `start..=end`, whole blocks
    /// through the one that takes it to `rows`, and the height after which
    /// more wait.
    pub(crate) fn address_page(
        &self,
        graph: &PersistentSnapshot,
        address: CoinKey,
        (start, end): (Height, Height),
        rows: usize,
    ) -> Result<(ChainHeadAddressEffects, Option<Height>), ChainHeadError> {
        let mut effects = ChainHeadAddressEffects::default();
        let mut next = None;
        let mut last = start;
        self.each_event(graph, address, (start, end), |event| {
            let height = event.position.height;
            let read = effects.outputs.len().saturating_add(effects.spends.len());
            if read >= rows && height > last {
                next = Some(height);
                return Ok(false);
            }
            last = height;
            join(graph, address, event, &mut effects)?;
            Ok(true)
        })?;
        Ok((effects, next))
    }

    /// The history as of the best tip.
    fn view(&self, graph: &PersistentSnapshot) -> Result<&Overlay, ChainHeadError> {
        let tip = graph.tip().hash();
        self.folded.overlay(&tip).ok_or_else(|| {
            super::read_failed("transparent history")(Failure(format!("no view of the tip {tip}")))
        })
    }

    /// Gives `each` event of `address` in the window at `start..=end`, in
    /// chain order, until it answers `false`.
    fn each_event(
        &self,
        graph: &PersistentSnapshot,
        address: CoinKey,
        (start, end): (Height, Height),
        mut each: impl FnMut(AddressEvent) -> Result<bool, ChainHeadError>,
    ) -> Result<(), ChainHeadError> {
        let overlay = self.view(graph)?;
        // nothing lies above a root at the last height
        let Some(first) = self.folded.root().height.checked_add(1) else {
            return Ok(());
        };
        // blocks trimmed since the last rebase are the store's to answer for
        let start = start.max(first).max(graph.lowest_retained_height());
        let end = end.min(graph.tip().height());
        if start > end {
            return Ok(());
        }
        let reader = address_history::Reader::new(overlay);
        for chunk in reader.events(address, start..=end, CHUNK_BYTES) {
            let events = chunk.map_err(|error| {
                super::read_failed("transparent history")(Failure::of("events", error))
            })?;
            for event in events {
                if !each(event)? {
                    return Ok(());
                }
            }
        }
        Ok(())
    }
}

/// Adds `event` to `effects` with the window's transaction it names.
fn join(
    graph: &PersistentSnapshot,
    address: CoinKey,
    event: AddressEvent,
    effects: &mut ChainHeadAddressEffects,
) -> Result<(), ChainHeadError> {
    let unheld = || {
        super::read_failed("transparent history")(Failure(format!(
            "an address event names {:?} index {}, which the window lacks",
            event.position, event.index
        )))
    };
    let block = graph
        .trunk_block(event.position.height)
        .ok_or_else(unheld)?;
    let tx = usize::try_from(event.position.tx_index)
        .ok()
        .and_then(|slot| block.block.transactions().get(slot))
        .ok_or_else(unheld)?;
    let index = usize::try_from(event.index).map_err(|_| unheld())?;
    let tx_index = TxIndex::from(event.position.tx_index);
    match event.kind {
        EventKind::Received => {
            // the shared outpoint index, of the key's kind
            let coin = tx
                .transparent
                .coin(event.index)
                .filter(|coin| {
                    matches!(
                        (coin, address),
                        (TransparentCoin::Legacy(_), CoinKey::Legacy(_))
                            | (TransparentCoin::Pq(_), CoinKey::Pq(_))
                    )
                })
                .ok_or_else(unheld)?;
            effects.outputs.push(LocatedTransparentOutput {
                address,
                outpoint: Outpoint {
                    txid: tx.txid,
                    index: event.index,
                },
                value: event.value,
                lock: coin.lock(),
                block: block.reference,
                tx_index,
            });
        }
        EventKind::Spent => {
            // a spend's index is in its own input list
            let inputs = match address {
                CoinKey::Legacy(_) => &tx.transparent.inputs,
                CoinKey::Pq(_) => &tx.transparent.pq_inputs,
            };
            let input = inputs.get(index).ok_or_else(unheld)?;
            effects.spends.push(LocatedTransparentSpend {
                address,
                outpoint: Outpoint {
                    txid: input.prev_txid,
                    index: input.prev_index,
                },
                value: event.value,
                block: block.reference,
                txid: tx.txid,
                tx_index,
                input_index: event.index,
            });
        }
    }
    Ok(())
}

pub(crate) async fn advance(
    enabled: &Enabled,
    prevouts: &dyn below::Prevouts,
    previous: Option<&AddressHistory>,
    graph: &PersistentSnapshot,
    root: BlockRef,
    transactions: Option<&Transactions>,
) -> Result<AddressHistory, Failure> {
    let previous = previous.map(|built| &built.folded);
    let seed = |root: BlockRef| address_history::State { tip: root };
    let folded =
        inputs::advance_resolved(enabled, prevouts, previous, graph, root, transactions, seed)
            .await?;
    Ok(AddressHistory { folded })
}
