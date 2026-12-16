//! One index folded over the window: a view per retained block above the root,
//! and the rows of the whole ancestry, searchable, at each chain tip.
//!
//! A block's view is its fold state and its own rows in one allocation. Only a
//! tip's overlay holds every row above the root: a fold extends its parent's,
//! which moves on with the tip, a reorg undoes a tip's back to the fork, and a
//! rebase drops the rows through the new root. So the window holds each row
//! once, not once per later block, and each step costs the blocks it moves by.

use std::collections::HashMap as StdHashMap;
use std::sync::Arc;

use imbl::{HashMap, Vector};
use zaino_indexes::{FoldBlock, Index};
use zaino_persistence::{NamespaceSpec, Overlay, Rows};
use zaino_primitives::types::{BlockHash, BlockRef};

use super::{Enabled, Failure};
use crate::snapshot::PersistentSnapshot;

/// The index after one block: the fold state to continue from, and what the
/// block itself wrote.
#[derive(Debug, Clone)]
pub(crate) struct View<S> {
    block: BlockRef,
    parent: BlockHash,
    /// The fold state after this block.
    pub(crate) state: S,
    rows: Rows,
}

/// An index over the window: the root it sits on, a view per retained block
/// from the root up (the root's holds the seed), and an overlay per tip.
pub(crate) struct Folded<I: Index> {
    root: BlockRef,
    specs: Arc<[NamespaceSpec]>,
    views: HashMap<BlockHash, Arc<View<I::State>>>,
    /// Canonical blocks above the root that the window has trimmed, ascending:
    /// their rows are part of every overlay until the next rebase.
    trimmed: Vector<(BlockRef, Rows)>,
    /// Each chain tip's rows above the root.
    overlays: StdHashMap<BlockHash, Overlay>,
    /// `false`: the fold's rows are never read here, so none is held.
    holds_rows: bool,
}

impl<I: Index> Clone for Folded<I> {
    fn clone(&self) -> Self {
        Self {
            root: self.root,
            specs: Arc::clone(&self.specs),
            views: self.views.clone(),
            trimmed: self.trimmed.clone(),
            overlays: self.overlays.clone(),
            holds_rows: self.holds_rows,
        }
    }
}

impl<I: Index> std::fmt::Debug for Folded<I> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Folded")
            .field("root", &self.root)
            .field("views", &self.views.len())
            .field("overlays", &self.overlays.len())
            .finish()
    }
}

impl<I: Index> Folded<I> {
    /// Seeded at `root` with the index's state there: the root holds no rows.
    pub(crate) fn seeded(root: BlockRef, state: I::State) -> Result<Self, Failure> {
        let specs: Arc<[NamespaceSpec]> = I::SCHEMA
            .specs()
            .map_err(|error| Failure::of("schema", error))?
            .into();
        let seed = View {
            block: root,
            parent: root.hash,
            state,
            rows: Rows::default(),
        };
        let overlay = over(&specs, root)?;
        Ok(Self {
            root,
            specs,
            views: HashMap::unit(root.hash, Arc::new(seed)),
            trimmed: Vector::new(),
            overlays: StdHashMap::from([(root.hash, overlay)]),
            holds_rows: true,
        })
    }

    /// [`seeded`](Self::seeded) for an index read through its state alone: no
    /// row is held, and no overlay answers.
    #[cfg(feature = "txout_set")]
    pub(crate) fn state_only(root: BlockRef, state: I::State) -> Result<Self, Failure> {
        Ok(Self {
            overlays: StdHashMap::new(),
            holds_rows: false,
            ..Self::seeded(root, state)?
        })
    }

    pub(crate) fn root(&self) -> BlockRef {
        self.root
    }

    pub(crate) fn view(&self, hash: &BlockHash) -> Option<&View<I::State>> {
        self.views.get(hash).map(Arc::as_ref)
    }

    pub(crate) fn has(&self, hash: &BlockHash) -> bool {
        self.views.contains_key(hash)
    }

    /// Every row above the root through the chain tip `tip`; `None` for a
    /// block that is not a tip, or has no view.
    pub(crate) fn overlay(&self, tip: &BlockHash) -> Option<&Overlay> {
        self.overlays.get(tip)
    }

    /// Every row above the root through `hash`. Where it is no tip: from the
    /// nearest tip, its blocks off this chain undone and the rest replayed, so
    /// a reorg costs its own depth; else all of them replayed over the root.
    pub(crate) fn overlay_at(&self, hash: &BlockHash) -> Result<Overlay, Failure> {
        let chain = self.chain(hash)?;
        let mut best = (chain.len(), over(&self.specs, self.root)?);
        let places: StdHashMap<BlockHash, usize> = chain
            .iter()
            .map(|(block, _)| block.hash)
            .chain([self.root.hash])
            .zip(0..)
            .collect();
        let mut least = chain.len();
        for tip in self.overlays.keys() {
            if let Some((cost, replay, overlay)) = self.back_to(tip, &places, least)? {
                least = cost;
                best = (replay, overlay);
            }
        }
        let (replay, mut overlay) = best;
        for (block, rows) in chain.iter().take(replay).rev() {
            overlay = overlay
                .replay(*block, rows)
                .map_err(|error| Failure::of("replay", error))?;
        }
        Ok(overlay)
    }

    /// The overlay of `tip` undone back to the first of its blocks in
    /// `places`, how many blocks are then left to replay, and the two's cost
    /// in blocks; `None` where that is not below `least`, or cannot be undone.
    fn back_to(
        &self,
        tip: &BlockHash,
        places: &StdHashMap<BlockHash, usize>,
        least: usize,
    ) -> Result<Option<(usize, usize, Overlay)>, Failure> {
        let mut undo = Vec::new();
        let mut at = *tip;
        let replay = loop {
            if let Some(place) = places.get(&at) {
                break *place;
            }
            if undo.len() >= least {
                return Ok(None);
            }
            let Some(view) = self.views.get(&at) else {
                return Ok(None);
            };
            undo.push(view.parent);
            at = view.parent;
        };
        let cost = undo.len().saturating_add(replay);
        let Some(held) = self.overlays.get(tip).filter(|_| cost < least) else {
            return Ok(None);
        };
        let mut overlay = held.clone();
        for parent in undo {
            let Some((block, rows)) = self.written(&parent) else {
                return Ok(None);
            };
            let undone = overlay
                .undone(block, &rows)
                .map_err(|error| Failure::of("undo", error))?;
            let Some(undone) = undone else {
                return Ok(None);
            };
            overlay = undone;
        }
        Ok(Some((cost, replay, overlay)))
    }

    /// The block `hash` and what it wrote; the root wrote nothing here.
    fn written(&self, hash: &BlockHash) -> Option<(BlockRef, Rows)> {
        if let Some(view) = self.views.get(hash) {
            return Some((view.block, view.rows.clone()));
        }
        let trimmed = self.trimmed.iter().find(|(block, _)| block.hash == *hash);
        trimmed.cloned()
    }

    /// The blocks from `hash` down to the root's child, with their rows.
    fn chain(&self, hash: &BlockHash) -> Result<Vec<(BlockRef, &Rows)>, Failure> {
        let mut chain = Vec::new();
        let mut at = *hash;
        while at != self.root.hash {
            if let Some(view) = self.views.get(&at) {
                chain.push((view.block, &view.rows));
                at = view.parent;
                continue;
            }
            let index = self
                .trimmed
                .iter()
                .position(|(block, _)| block.hash == at)
                .ok_or_else(|| Failure(format!("no view of {at}, an ancestor of {hash}")))?;
            let mut through: Vec<_> = self
                .trimmed
                .iter()
                .take(index.saturating_add(1))
                .map(|(block, rows)| (*block, rows))
                .collect();
            through.reverse();
            chain.extend(through);
            break;
        }
        Ok(chain)
    }

    /// Whether the views still sit under the trunk: the root is a trunk
    /// block, or (the root below the window) the trunk's floor has a view.
    pub(crate) fn under_trunk(&self, graph: &PersistentSnapshot) -> bool {
        graph.is_trunk_block(self.root)
            || graph
                .trunk_block(graph.lowest_retained_height())
                .is_some_and(|floor| self.has(&floor.hash()))
    }

    /// `block` folded from `state` (the parent's, possibly prepared by the
    /// caller) onto the parent's view; the parent's overlay moves on to it.
    pub(crate) fn fold(
        &mut self,
        parent: &BlockHash,
        state: &I::State,
        block: &FoldBlock,
    ) -> Result<(), Failure> {
        if !self.has(parent) {
            return Err(Failure(format!("no view of the parent {parent}")));
        }
        let fold = I::fold(Some(state), block).map_err(|error| Failure::of("fold", error))?;
        let block = block.reference();
        let rows = match self.holds_rows {
            false => Rows::default(),
            true => {
                let overlay = match self.overlays.remove(parent) {
                    Some(overlay) => overlay,
                    None => self.overlay_at(parent)?,
                }
                .with(block, fold.ops)
                .map_err(|error| Failure::of("overlay", error))?;
                let rows = overlay.last_rows().clone();
                self.overlays.insert(block.hash, overlay);
                rows
            }
        };
        self.views.insert(
            block.hash,
            Arc::new(View {
                block,
                parent: *parent,
                state: fold.next,
                rows,
            }),
        );
        Ok(())
    }

    /// Views of blocks `graph` no longer retains dropped (the root's stays).
    /// A trimmed canonical block above the root keeps its rows, which every
    /// rebuild replays.
    pub(crate) fn retain(&mut self, graph: &PersistentSnapshot) {
        let root = self.root.hash;
        let floor = graph.trunk_block(graph.lowest_retained_height());
        if let Some(floor) = floor.filter(|_| self.holds_rows) {
            let mut fell = Vec::new();
            let mut at = floor.parent_hash;
            while let Some(view) = self.views.get(&at).filter(|_| at != root) {
                fell.push((view.block, view.rows.clone()));
                at = view.parent;
            }
            self.trimmed.extend(fell.into_iter().rev());
        }
        let kept = |hash: &BlockHash| *hash == root || graph.retained(hash);
        self.views.retain(|hash, _| kept(hash));
        if self.holds_rows {
            // a branch whose own lower blocks were trimmed has lost their
            // rows, so nothing above them can be rebuilt
            for block in graph.above(self.root.height) {
                if !graph.is_trunk_block(block.reference) && !self.joins(&block.parent_hash) {
                    self.views.remove(&block.hash());
                }
            }
        }
        let views = &self.views;
        self.overlays.retain(|hash, _| views.contains_key(hash));
    }

    /// Whether every row through `hash` is held: it has a view, or is a
    /// trimmed canonical block above the root.
    fn joins(&self, hash: &BlockHash) -> bool {
        self.has(hash) || self.trimmed.iter().any(|(block, _)| block.hash == *hash)
    }

    /// This index over `root` instead, seeded there with `state`: every
    /// retained block above it keeps its view, and the overlays are rebuilt
    /// over the new root. Blocks at or below it, and a branch that left the
    /// trunk below it, lose their views.
    pub(crate) fn rebased(
        &self,
        root: BlockRef,
        state: I::State,
        above: &[Arc<zaino_chain_head::ChainHeadBlock>],
    ) -> Result<Self, Failure> {
        let mut next = Self::seeded(root, state)?;
        next.holds_rows = self.holds_rows;
        next.overlays.clear();
        next.trimmed = self
            .trimmed
            .iter()
            .filter(|(block, _)| block.height > root.height)
            .cloned()
            .collect();
        for block in above {
            let Some(view) = self.views.get(&block.hash()) else {
                continue;
            };
            if next.joins(&block.parent_hash) {
                next.views.insert(block.hash(), Arc::clone(view));
            }
        }
        // the tips' overlays less the blocks through the new root, which
        // every chain left above it descends from
        if self.holds_rows && self.joins(&root.hash) {
            let covered: Vec<&Rows> = self
                .chain(&root.hash)?
                .into_iter()
                .map(|(_, rows)| rows)
                .collect();
            for (tip, overlay) in &self.overlays {
                if next.has(tip) && *tip != root.hash {
                    let overlay = overlay
                        .rebased(root, &covered)
                        .map_err(|error| Failure::of("rebase", error))?;
                    next.overlays.insert(*tip, overlay);
                }
            }
        }
        Ok(next)
    }

    /// An overlay at each of `graph`'s chain tips that has a view, and at no
    /// other block. Rebuilds run off the async threads, under the head's CPU
    /// share.
    pub(crate) async fn settled(
        mut self,
        enabled: &Enabled,
        graph: &PersistentSnapshot,
    ) -> Result<Self, Failure>
    where
        I: 'static,
        I::State: Send + Sync + 'static,
    {
        if !self.holds_rows {
            return Ok(self);
        }
        let tips: Vec<BlockHash> = graph
            .tips()
            .into_iter()
            .filter(|tip| self.has(tip))
            .collect();
        if tips.iter().any(|tip| !self.overlays.contains_key(tip)) {
            let _fold = enabled
                .folds
                .acquire()
                .await
                .map_err(|error| Failure::of("folds", error))?;
            let wanted = tips.clone();
            self = tokio::task::spawn_blocking(move || {
                for tip in wanted {
                    if !self.overlays.contains_key(&tip) {
                        let overlay = self.overlay_at(&tip)?;
                        self.overlays.insert(tip, overlay);
                    }
                }
                Ok::<_, Failure>(self)
            })
            .await
            .map_err(|error| Failure::of("rebuild task", error))??;
        }
        self.overlays.retain(|hash, _| tips.contains(hash));
        Ok(self)
    }
}

/// An overlay over `root`, holding nothing.
fn over(specs: &[NamespaceSpec], root: BlockRef) -> Result<Overlay, Failure> {
    Overlay::new(specs, Some(root)).map_err(|error| Failure::of("overlay", error))
}
