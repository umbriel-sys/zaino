//! `txout_set`: I-11 over the window, seeded with the finalised set at the
//! root. Each transaction's remaining count is fetched below the root the
//! first time the window spends one of its outputs; folding in block order,
//! nothing spent from it before, so the store's count is the same wherever
//! the store's tip sits between the root and that block's parent. The set is
//! read through the fold's state alone, so its rows are not held.

use std::sync::Arc;
use std::time::Duration;

use zaino_indexes::tx_out_set::{self, TxOutSet as Index};
use zaino_primitives::txout_commitment::TxOutSetAccumulator;
use zaino_primitives::types::{BlockRef, TransactionId};

use super::folded::Folded;
use super::transactions::Transactions;
use super::{below, due_for_rebase, inputs, kept, Enabled, Failure};
use crate::snapshot::PersistentSnapshot;

pub(super) const NAME: &str = "txout_set";

/// What this extension drives below the root.
#[derive(Clone)]
pub(crate) struct Ports {
    pub(crate) prevouts: Arc<dyn below::Prevouts>,
    pub(crate) remaining: Arc<dyn below::Remaining>,
    pub(crate) accumulator: Arc<dyn below::Accumulator>,
}

#[derive(Debug, Clone)]
pub(crate) struct TxOutSet {
    pub(super) folded: Folded<Index>,
}

impl TxOutSet {
    pub(crate) fn retain(&mut self, graph: &PersistentSnapshot) {
        self.folded.retain(graph);
    }

    /// The root the views sit on.
    #[cfg(test)]
    pub(crate) fn root(&self) -> BlockRef {
        self.folded.root()
    }

    /// The view after the block `hash`.
    #[cfg(test)]
    pub(crate) fn view(
        &self,
        hash: &zaino_primitives::types::BlockHash,
    ) -> Option<&super::folded::View<tx_out_set::State>> {
        self.folded.view(hash)
    }

    /// The set after the tip.
    pub(crate) fn txout_set(&self, graph: &PersistentSnapshot) -> Option<TxOutSetAccumulator> {
        self.folded
            .view(&graph.tip().hash())
            .map(|view| view.state.accumulator)
    }

    async fn catch_up(
        &mut self,
        enabled: &Enabled,
        ports: &Ports,
        graph: &PersistentSnapshot,
        transactions: &Transactions,
    ) -> Result<(), Stopped> {
        let root = self.folded.root();
        for block in inputs::above(graph, root) {
            if self.folded.has(&block.hash()) || !self.folded.has(&block.parent_hash) {
                continue;
            }
            let parent = block.parent_hash;
            let locate = |outpoint: &zaino_primitives::types::Outpoint| {
                transactions.locate(graph, inputs::parent_of(&block), outpoint.txid)
            };
            let as_of = inputs::below_as_of(enabled, root);
            let prevouts =
                inputs::prevouts(&block, graph, locate, ports.prevouts.as_ref(), as_of).await?;
            let mut state = self
                .folded
                .view(&parent)
                .map(|view| view.state.clone())
                .ok_or_else(|| Failure(format!("no view of the parent {parent}")))?;
            let unknown: Vec<TransactionId> = inputs::below_root_txids(&block, locate, root)?
                .into_iter()
                .filter(|txid| !state.remaining.contains_key(txid))
                .collect();
            if !unknown.is_empty() {
                let remaining = ports
                    .remaining
                    .remaining_outputs(root, &unknown)
                    .await
                    .map_err(|error| Failure::of("remaining outputs below the root", error))?;
                if !descends(graph, block.reference, remaining.as_of) {
                    return Err(Stopped::Ahead {
                        as_of: remaining.as_of,
                        block: block.reference,
                    });
                }
                for (txid, count) in unknown.into_iter().zip(remaining.counts) {
                    if let Some(count) = count {
                        state.remaining.insert(txid, count);
                    }
                }
            }
            let fold_block = inputs::fold_block(
                &block,
                &enabled.schedule,
                Some(&prevouts),
                Default::default(),
            )?;
            let _fold = enabled
                .folds
                .acquire()
                .await
                .map_err(|error| Failure::of("folds", error))?;
            let folded = self.folded.clone();
            self.folded = tokio::task::spawn_blocking(move || {
                let mut folded = folded;
                folded.fold(&parent, &state, &fold_block)?;
                Ok::<_, Failure>(folded)
            })
            .await
            .map_err(|error| Failure::of("fold task", error))??;
        }
        Ok(())
    }
}

/// Whether the retained `block` descends from `ancestor`. A block below the
/// window is final, so every retained block descends from it.
fn descends(graph: &PersistentSnapshot, block: BlockRef, ancestor: BlockRef) -> bool {
    ancestor.height < block.height
        && (ancestor.height < graph.lowest_retained_height()
            || graph
                .ancestor_at(&block.hash, ancestor.height)
                .is_some_and(|held| held.reference == ancestor))
}

/// The state at the root: the finalised set, and no counts yet (fetched on
/// first spend).
fn seed_state(root: BlockRef, accumulator: TxOutSetAccumulator) -> tx_out_set::State {
    tx_out_set::State {
        tip: root,
        accumulator,
        remaining: imbl::HashMap::new(),
    }
}

pub(crate) async fn advance(
    enabled: &Enabled,
    ports: &Ports,
    previous: Option<&TxOutSet>,
    graph: &PersistentSnapshot,
    root: BlockRef,
    transactions: Option<&Transactions>,
) -> Result<TxOutSet, Failure> {
    let transactions = transactions.ok_or_else(|| {
        Failure("needs the transactions extension, which is not built".to_owned())
    })?;
    let Some(built) = previous.filter(|built| built.folded.under_trunk(graph)) else {
        return seeded(enabled, ports, graph, root, transactions).await;
    };
    let mut built = match due_for_rebase(built.folded.root(), root) {
        false => built.clone(),
        true => match accumulator(root, ports).await {
            Ok(accumulator) => TxOutSet {
                folded: built.folded.rebased(
                    root,
                    seed_state(root, accumulator),
                    &inputs::above(graph, root),
                )?,
            },
            Err(failure) => kept(NAME, &failure, built),
        },
    };
    built.catch_up(enabled, ports, graph, transactions).await?;
    Ok(built)
}

/// How often a seed starts over where the set's index is past the root.
const SEED_ATTEMPTS: usize = 3;
/// How long each waits for the store's tip to reach that index, and how often
/// it looks.
const TIP_WAIT: Duration = Duration::from_secs(1);
const TIP_POLL: Duration = Duration::from_millis(10);

/// The set seeded at `root` and caught up. The store commits a block to one
/// index at a time, so the set's can be past the store's tip, and its counts
/// then include the first blocks to fold: the seed starts over at that block
/// once the store's tip has reached it.
async fn seeded(
    enabled: &Enabled,
    ports: &Ports,
    graph: &PersistentSnapshot,
    root: BlockRef,
    transactions: &Transactions,
) -> Result<TxOutSet, Failure> {
    let mut root = root;
    let mut attempt = 1usize;
    loop {
        let state = seed_state(root, accumulator(root, ports).await?);
        let mut built = TxOutSet {
            folded: Folded::state_only(root, state)?,
        };
        let ahead = match built.catch_up(enabled, ports, graph, transactions).await {
            Ok(()) => return Ok(built),
            Err(Stopped::Ahead { as_of, .. }) if attempt < SEED_ATTEMPTS => as_of,
            Err(stopped) => return Err(stopped.into()),
        };
        attempt = attempt.saturating_add(1);
        let reached = async {
            while enabled
                .store_tip()
                .is_none_or(|tip| tip.height < ahead.height)
            {
                tokio::time::sleep(TIP_POLL).await;
            }
        };
        tokio::time::timeout(TIP_WAIT, reached).await.map_err(|_| {
            Failure(format!(
                "the store's tip did not reach its set's, {ahead:?}"
            ))
        })?;
        root = super::root_of(graph, enabled.store_tip())?;
    }
}

/// Why a catch-up stopped.
enum Stopped {
    /// The counts are after `as_of`, which `block`, the next to fold, does not
    /// descend from: they may include what it spends.
    Ahead {
        as_of: BlockRef,
        block: BlockRef,
    },
    Failed(Failure),
}

impl From<Failure> for Stopped {
    fn from(failure: Failure) -> Self {
        Self::Failed(failure)
    }
}

impl From<Stopped> for Failure {
    fn from(stopped: Stopped) -> Self {
        match stopped {
            Stopped::Ahead { as_of, block } => Self(format!(
                "remaining outputs below the root: counted after {as_of:?}, which {block:?} does not descend from"
            )),
            Stopped::Failed(failure) => failure,
        }
    }
}

async fn accumulator(root: BlockRef, ports: &Ports) -> Result<TxOutSetAccumulator, Failure> {
    ports
        .accumulator
        .accumulator_at(root)
        .await
        .map_err(|error| Failure::of("accumulator at the root", error))
}
