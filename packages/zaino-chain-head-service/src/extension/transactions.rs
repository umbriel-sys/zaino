//! `transactions`: I-03 (txid → position) and I-09 (outpoint → spender) over
//! the window. Needs nothing below the root.

use zaino_chain_head::snapshot::{
    ChainHeadTransactionLocations, ChainHeadTxPosition, SpenderLocation,
};
use zaino_indexes::{spent, txid_location};
use zaino_primitives::types::{BlockRef, BlockTxPosition, Outpoint, TransactionId, TxIndex};

use super::folded::Folded;
use super::{due_for_rebase, inputs, Enabled, Failure};
use crate::snapshot::{Branch, PersistentSnapshot};

pub(super) const NAME: &str = "transactions";

/// An index row naming a transaction the window does not hold.
fn unheld(position: BlockTxPosition) -> Failure {
    Failure(format!(
        "an index row names {position:?}, which the window lacks"
    ))
}

/// Whether the window still holds the block at `position`: the rows of those
/// trimmed since the last rebase stay, and the store answers for them.
fn in_window(graph: &PersistentSnapshot, position: &BlockTxPosition) -> bool {
    position.height >= graph.lowest_retained_height()
}

/// Every place `branch`'s own blocks hold `txid`.
fn searched<'a>(
    branch: &'a Branch,
    txid: &'a TransactionId,
) -> impl Iterator<Item = ChainHeadTxPosition> + 'a {
    branch.blocks().flat_map(move |block| {
        let transactions = (0u32..).zip(block.block.transactions());
        transactions
            .filter(move |(_, tx)| tx.txid == *txid)
            .map(move |(index, _)| ChainHeadTxPosition {
                block: block.reference,
                tx_index: TxIndex::from(index),
            })
    })
}

/// The two indexes, folded in step over the same blocks.
#[derive(Debug, Clone)]
pub(crate) struct Transactions {
    pub(crate) locations: Folded<txid_location::TxidLocation>,
    pub(crate) spent: Folded<spent::Spent>,
}

impl Transactions {
    fn seeded(root: BlockRef) -> Result<Self, Failure> {
        Ok(Self {
            locations: Folded::seeded(root, txid_location::State { tip: root })?,
            spent: Folded::seeded(root, spent::State { tip: root })?,
        })
    }

    pub(crate) fn retain(&mut self, graph: &PersistentSnapshot) {
        self.locations.retain(graph);
        self.spent.retain(graph);
    }

    /// Where `txid` sits at or below the block `as_of` on its own chain;
    /// `None` where nothing folded placed it there. The position can be in a
    /// block the window has trimmed since the last rebase.
    pub(crate) fn locate(
        &self,
        graph: &PersistentSnapshot,
        as_of: BlockRef,
        txid: TransactionId,
    ) -> Result<Option<BlockTxPosition>, Failure> {
        let tip = graph.tip_over(as_of);
        let overlay = self
            .locations
            .overlay(&tip)
            .ok_or_else(|| Failure(format!("no view of the tip {tip}")))?;
        let position = txid_location::Reader::new(overlay)
            .position(txid)
            .map_err(|error| Failure::of("txid location", error))?;
        Ok(position.filter(|position| position.height <= as_of.height))
    }

    /// Every place the window holds `txid`: on the trunk, and on each branch
    /// above its fork.
    pub(crate) fn transaction_locations(
        &self,
        graph: &PersistentSnapshot,
        txid: &TransactionId,
    ) -> Result<ChainHeadTransactionLocations, Failure> {
        let mut locations = ChainHeadTransactionLocations::default();
        let best = self.locate(graph, graph.tip().reference, *txid)?;
        if let Some(position) = best.filter(|position| in_window(graph, position)) {
            let block = graph
                .trunk_block(position.height)
                .ok_or_else(|| unheld(position))?;
            locations.best_chain = Some(ChainHeadTxPosition {
                block: block.reference,
                tx_index: TxIndex::from(position.tx_index),
            });
        }
        for branch in graph.branches() {
            let branch_tip = branch
                .tip()
                .ok_or_else(|| Failure("a branch without blocks".to_owned()))?;
            // a branch that left the trunk below the root has no views: what
            // is left of it is searched itself, until it leaves the window
            if self.locations.overlay(&branch_tip.hash()).is_none() {
                locations.non_best_chain.extend(searched(branch, txid));
                continue;
            }
            let Some(position) = self.locate(graph, branch_tip.reference, *txid)? else {
                continue;
            };
            // a position below the fork is the trunk's, already reported
            if position.height <= branch.fork().height {
                continue;
            }
            let block = branch
                .block_at(position.height)
                .ok_or_else(|| unheld(position))?;
            locations.non_best_chain.push(ChainHeadTxPosition {
                block: block.reference,
                tx_index: TxIndex::from(position.tx_index),
            });
        }
        Ok(locations)
    }

    /// The canonical spender of each outpoint the window spent.
    pub(crate) fn outpoint_spenders(
        &self,
        graph: &PersistentSnapshot,
        outpoints: &[Outpoint],
    ) -> Result<Vec<Option<SpenderLocation>>, Failure> {
        let tip = graph.tip().hash();
        let overlay = self
            .spent
            .overlay(&tip)
            .ok_or_else(|| Failure(format!("no view of the tip {tip}")))?;
        let spenders = spent::Reader::new(overlay)
            .spenders(outpoints)
            .map_err(|error| Failure::of("spenders", error))?;
        spenders
            .into_iter()
            .map(|spender| {
                // one in a trimmed block is the store's to answer
                let held = spender.filter(|spender| in_window(graph, &spender.position));
                let Some(spender) = held else {
                    return Ok(None);
                };
                let block = graph
                    .trunk_block(spender.position.height)
                    .ok_or_else(|| unheld(spender.position))?;
                let tx = usize::try_from(spender.position.tx_index)
                    .ok()
                    .and_then(|slot| block.block.transactions().get(slot))
                    .ok_or_else(|| unheld(spender.position))?;
                Ok(Some(SpenderLocation {
                    block: block.reference,
                    txid: tx.txid,
                    tx_index: TxIndex::from(spender.position.tx_index),
                    input_index: spender.input,
                    list: spender.list,
                }))
            })
            .collect()
    }

    /// Folds every retained block above the root that has no view yet.
    async fn catch_up(
        &mut self,
        enabled: &Enabled,
        graph: &PersistentSnapshot,
    ) -> Result<(), Failure> {
        for block in inputs::above(graph, self.locations.root()) {
            if self.locations.has(&block.hash()) {
                continue;
            }
            if !self.locations.has(&block.parent_hash) {
                continue;
            }
            let fold_block =
                inputs::fold_block(&block, &enabled.schedule, None, Default::default())?;
            let _fold = enabled
                .folds
                .acquire()
                .await
                .map_err(|error| Failure::of("folds", error))?;
            let (locations, spent) = (self.locations.clone(), self.spent.clone());
            let (block_hash, parent) = (block.hash(), block.parent_hash);
            let folded = tokio::task::spawn_blocking(move || {
                let mut locations = locations;
                let mut spent = spent;
                let state = locations
                    .view(&parent)
                    .map(|view| view.state.clone())
                    .ok_or_else(|| Failure(format!("no view of the parent {parent}")))?;
                locations.fold(&parent, &state, &fold_block)?;
                let state = spent
                    .view(&parent)
                    .map(|view| view.state.clone())
                    .ok_or_else(|| Failure(format!("no view of the parent {parent}")))?;
                spent.fold(&parent, &state, &fold_block)?;
                Ok::<_, Failure>((locations, spent))
            })
            .await
            .map_err(|error| Failure::of("fold task", error))??;
            self.locations = folded.0;
            self.spent = folded.1;
            debug_assert!(self.locations.has(&block_hash));
        }
        Ok(())
    }
}

/// This extension after `graph` was built.
pub(crate) async fn advance(
    enabled: &Enabled,
    previous: Option<&Transactions>,
    graph: &PersistentSnapshot,
    root: BlockRef,
) -> Result<Transactions, Failure> {
    let under_trunk = |built: &&Transactions| {
        built.locations.under_trunk(graph) && built.spent.under_trunk(graph)
    };
    let mut built = match previous.filter(under_trunk) {
        Some(built) if due_for_rebase(built.locations.root(), root) => {
            let above = inputs::above(graph, root);
            let locations = txid_location::State { tip: root };
            Transactions {
                locations: built.locations.rebased(root, locations, &above)?,
                spent: built
                    .spent
                    .rebased(root, spent::State { tip: root }, &above)?,
            }
        }
        Some(built) => built.clone(),
        None => Transactions::seeded(root)?,
    };
    built.catch_up(enabled, graph).await?;
    Ok(Transactions {
        locations: built.locations.settled(enabled, graph).await?,
        spent: built.spent.settled(enabled, graph).await?,
    })
}
