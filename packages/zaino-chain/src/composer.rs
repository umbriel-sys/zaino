//! Zaino's implementation of the ChainView ports.
//!
//! # The mechanism
//!
//! `Coverage` says who answers which heights; every read asks it and then
//! asks the provider it named. A point read is one segment, a range read is
//! several stitched in height order, and there is nothing between the reads and
//! that decision.
//!
//! # Generic over ports, not implementations
//!
//! The parameters are bounded by [`ChainStoreService`],
//! [`ChainHeadBlockService`] and [`ChainViewSource`] — ports, all three. No
//! adapter is named here, and each read trait is implemented under *its own*
//! bounds, so a store that builds only a compact index yields a view offering
//! compact reads and genuinely not offering spend status. Mixing this crate's
//! composer with someone else's store, or someone else's composer with these
//! ports, is the same amount of work.

pub(crate) mod config;
pub(crate) mod coverage;
pub(crate) mod fetch;
#[cfg(feature = "frames")]
mod frames;
pub(crate) mod stream;
pub(crate) mod sync;

use std::sync::Arc;

use futures::Stream;
use std::collections::HashMap;
use tokio::sync::{watch, Semaphore};
use zaino_chain_head::{
    ChainHeadBlock, ChainHeadBlockService, ChainHeadCompactBlockService, ChainHeadError,
    ChainHeadHistoryTreeService, ChainHeadSnapshot, ChainHeadTransactionService,
    ChainHeadTransparentHistoryService, ChainHeadTreeStateService, ChainHeadTxOutSetService,
    HeadCapabilities, HeadCapability,
};
use zaino_chain_store::{
    ChainStoreError, ChainStoreReader, ChainStoreService,
    CompactBlockRead as StoreCompactBlockRead, HistoryEpoch, HistoryTreeIndex, PoolFilter,
    SpentOutputIndex, StoreCapability, TransactionIndex, TransparentHistoryIndex, TreeRootsIndex,
    TreeStateIndex, TxOutSetAccumulator, TxOutSetIndex,
};
use zaino_primitives::types::{
    legacy_tree_from_frontier,
    rpc::{ChainTip, TransactionVerbose, TransactionVerbosity},
    AbsoluteChainWork, AddressBalance, AddressDelta, BlockConfirmations, BlockHash, BlockHeader,
    BlockRef, ChainStateEpoch, CoinAddress, CoinKey, CompactBlock, Height, Outpoint, PoolFrontier,
    PoolTreestate, PreIndexCompactTx, ShieldedPool, SignedZatoshis, SubtreeIndex, SubtreeRoot,
    TransactionId, TransactionLocation, TransparentCoin, TransparentLock, Treestate, Utxo,
    Zatoshis, ZatoshisFlowSum,
};

use zaino_source::{TransactionAnswer, UtxoPage};

use crate::block::ChainBlock;
use crate::capability::{
    Answerable, ChainCapability, ServedCapabilities, ServiceabilityManifest, ServiceableRange,
};
use crate::error::{ChainViewError, Result};
use crate::ports::{
    AddressRead, BlockRead, ChainView, ChainViewSnapshot, CompactBlockRead, ForkReconcile,
    HistoryTreeRead, PrevoutRead, SpendRead, TransactionRead, TreestateRead, TxOutSetRead,
};
use crate::source::ChainViewSource;
use crate::types::{
    BlockId, ChainScope, ChainTxPosition, Locator, SpendStatus, TransactionLocations,
};

use coverage::{Coverage, Provider};

pub use config::ChainViewConfig;
pub use sync::ChainViewSync;

/// A chain view over a store, a chain head, and a validator.
#[derive(Debug, Clone)]
pub struct ChainViewComposer<Store, Head, Source> {
    store: Store,
    head: Head,
    source: Arc<Source>,
    config: Arc<ChainViewConfig>,
    /// What this deployment has chosen to offer.
    ///
    /// Read by the manifest and by the reads alike, which is what stops
    /// "advertise" and "answer" drifting apart.
    served: ServedCapabilities,
    /// Bounds validator fetches across every client sharing this view.
    ///
    /// On the composer, not the snapshot: one per snapshot would be one per
    /// client, which is exactly the unbounded case this prevents.
    permits: Arc<Semaphore>,
    /// Encoded compact blocks every client shares.
    #[cfg(feature = "frames")]
    frames: Arc<frames::FrameCache>,
    /// Runs between the head and store reads of `snapshot`.
    #[cfg(test)]
    between_reads: BetweenReads,
}

/// A test's hook between the head and store reads of a snapshot, where it
/// moves the store.
#[cfg(test)]
#[derive(Clone, Default)]
struct BetweenReads(Option<Arc<dyn Fn() + Send + Sync>>);

#[cfg(test)]
impl core::fmt::Debug for BetweenReads {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("BetweenReads")
    }
}

impl<Store, Head, Source> ChainViewComposer<Store, Head, Source>
where
    Store: ChainStoreService,
    Head: ChainHeadBlockService,
    Source: ChainViewSource,
{
    /// A chain view over these three providers, offering everything they can
    /// answer.
    ///
    /// The right constructor for a deployment with nothing to withhold, which
    /// is every deployment in this workspace. Offering everything is not a
    /// claim that everything is answerable: the manifest still reports a
    /// capability the tiers cannot supply as
    /// [`Absent`](crate::Answerable::Absent), because it consults coverage and
    /// the store's index set as well.
    ///
    /// Use [`builder`](Self::builder) to offer less than the tiers can do.
    pub fn new(store: Store, head: Head, source: Arc<Source>, config: ChainViewConfig) -> Self {
        Self::assembled(store, head, source, config, ServedCapabilities::ALL)
    }

    /// A chain view offering only the capabilities named on the way out.
    ///
    /// Starts at [`ServedCapabilities::CORE`] — the capabilities every chain
    /// view answers — and takes the three optional ones by name. See
    /// [`ChainViewComposerBuilder`].
    pub fn builder(
        store: Store,
        head: Head,
        source: Arc<Source>,
    ) -> ChainViewComposerBuilder<Store, Head, Source> {
        ChainViewComposerBuilder {
            store,
            head,
            source,
            config: ChainViewConfig::default(),
            served: ServedCapabilities::CORE,
        }
    }

    /// The one assembly path, shared by both constructors.
    fn assembled(
        store: Store,
        head: Head,
        source: Arc<Source>,
        config: ChainViewConfig,
        served: ServedCapabilities,
    ) -> Self {
        let permits = Arc::new(Semaphore::new(config.passthrough_permits));
        #[cfg(feature = "frames")]
        let frames = Arc::new(frames::FrameCache::new(config.frame_cache_bytes));
        Self {
            store,
            head,
            source,
            config: Arc::new(config),
            served,
            permits,
            #[cfg(feature = "frames")]
            frames,
            #[cfg(test)]
            between_reads: BetweenReads::default(),
        }
    }

    /// This view with `hook` run between the head and store reads.
    #[cfg(test)]
    fn between_reads(mut self, hook: impl Fn() + Send + Sync + 'static) -> Self {
        self.between_reads = BetweenReads(Some(Arc::new(hook)));
        self
    }

    /// Captures the view every read is answered from.
    ///
    /// # Captured together, and only once
    ///
    /// The watermark and the chain-head snapshot are read here in one call.
    /// That is the coherence mechanism: read apart, the watermark could claim
    /// the store covers a height the pinned head still thinks is recent, and a
    /// read there would be answered by a store holding it under a *different
    /// hash* than the caller's view believes.
    ///
    /// Coverage is derived here too, so provider selection is later just
    /// arithmetic on two `Option<Height>`s. Reading the chain head's floor
    /// walks a boxed iterator, so doing it per read would allocate once per
    /// decision per client.
    pub fn snapshot(&self) -> ComposerSnapshot<Store::Reader, Head::Snapshot, Source> {
        // The head first: the store only advances, so the reader's tip is then
        // at or above the head's starting block and no range falls between.
        let head = self.head.current();
        #[cfg(test)]
        if let Some(hook) = &self.between_reads.0 {
            hook();
        }
        let reader = self.store.reader();

        let store_top = self
            .config
            .store_enabled
            .then(|| reader.watermark().tip.map(|tip| tip.height))
            .flatten();
        let head_range = head
            .best_chain()
            .next()
            .map(|floor| (floor.height(), head.best_tip().height));
        let work_anchor = head.work_anchor();

        ComposerSnapshot {
            reader,
            head,
            coverage: Coverage {
                store_top,
                head: head_range,
                work_anchor,
                source_fills: self.config.passthrough_enabled,
            },
            served: self.served,
            chainwork_offset: Arc::new(tokio::sync::OnceCell::new()),
            fetch: fetch::Fetcher::new(
                Arc::clone(&self.source),
                Arc::clone(&self.permits),
                Arc::clone(&self.config),
            ),
            config: Arc::clone(&self.config),
            #[cfg(feature = "frames")]
            frames: Arc::clone(&self.frames),
        }
    }

    /// What this view offers, and how far.
    ///
    /// Derived by walking [`ChainCapability::ALL`] against live coverage, so a
    /// capability cannot be advertised here and refused by a read.
    fn manifest(
        &self,
        store_capabilities: zaino_chain_store::StoreCapabilities,
    ) -> ServiceabilityManifest {
        let snapshot = self.snapshot();
        let coverage = snapshot.coverage;
        let head_capabilities = snapshot.head.capabilities();
        let config = &self.config;
        let served = self.served;

        ServiceabilityManifest::derive(|capability| {
            // Withheld by this deployment. Checked before anything about the
            // providers, because a capability nobody offers has no height to
            // report and the reads refuse it for the same reason.
            if !served.contains(capability) {
                return Answerable::Absent;
            }
            serviceability(
                capability,
                coverage,
                store_capabilities,
                head_capabilities,
                config,
            )
        })
    }
}

/// How far one capability is answerable.
///
/// The policy table, kept readable *as a table*: this is what a reviewer checks
/// when asking why a deployment does not advertise something.
fn serviceability(
    capability: ChainCapability,
    coverage: Coverage,
    store_capabilities: zaino_chain_store::StoreCapabilities,
    head_capabilities: HeadCapabilities,
    config: &ChainViewConfig,
) -> Answerable {
    let Some(tip) = coverage.chain_tip() else {
        return Answerable::NotAnswerable;
    };
    let has = |capability: StoreCapability| {
        config.store_enabled && store_capabilities.contains(capability)
    };
    let local = |store: StoreCapability, head: HeadCapability| {
        both_build(config, store_capabilities, store, head_capabilities, head)
    };
    let passthrough = config.passthrough_enabled;
    // Answered locally across the whole chain when nothing lies between the
    // halves, else not yet; the validator answers where `passthrough`.
    let merged = |store: StoreCapability, head: HeadCapability| match (
        passthrough,
        local(store, head),
        coverage.contiguous(),
    ) {
        (true, _, _) => Answerable::ToHeight(tip),
        (false, true, true) => Answerable::ToHeight(tip),
        (false, true, false) => Answerable::NotAnswerable,
        (false, false, _) => Answerable::Absent,
    };

    // The contiguous ceiling: everything up to here is answerable from the
    // local providers alone. Below a hole that is the store's top; with no hole
    // it is the tip.
    let local_ceiling = match coverage.gap_from() {
        None => Some(tip),
        Some(gap) => gap.checked_sub(1),
    };

    match capability {
        // Answered from whichever provider covers the height, and the validator
        // can stand in for either — so a hole does not cap these. An indexed
        // block joins the compact transactions with the tree roots, so the
        // store answers it only with both indexes.
        ChainCapability::Blocks | ChainCapability::CompactBlocks => {
            let local = has(StoreCapability::CompactBlocks)
                && (capability == ChainCapability::CompactBlocks
                    || has(StoreCapability::TreeRoots));
            if !local && !passthrough {
                return Answerable::Absent;
            }
            if passthrough {
                Answerable::ToHeight(tip)
            } else {
                local_ceiling.map_or(Answerable::NotAnswerable, Answerable::ToHeight)
            }
        }

        // No provider but the validator holds consensus bytes.
        ChainCapability::Transactions => {
            if passthrough {
                Answerable::ToHeight(tip)
            } else {
                Answerable::Absent
            }
        }

        // The store's trees to its tip, the head's above it; the validator
        // where either half is missing.
        ChainCapability::Treestate | ChainCapability::SubtreeRoots => {
            merged(StoreCapability::TreeState, HeadCapability::TreeState)
        }

        // The recent window's own graph; independent of what lies below it.
        ChainCapability::ChainTips => Answerable::ToHeight(tip),

        // Zaino's own indexes. The validator runs none of these, so a hole caps
        // them at the contiguous ceiling rather than being filled — and without
        // the index they are absent outright.
        ChainCapability::SpendStatus | ChainCapability::Prevouts => {
            if !local(StoreCapability::SpentOutputs, HeadCapability::Transactions) {
                return Answerable::Absent;
            }
            local_ceiling.map_or(Answerable::NotAnswerable, Answerable::ToHeight)
        }
        // The head's `txout_set` extension: the store's set at its tip folded
        // up to the head's tip. Not answerable until the head has built it.
        ChainCapability::TxOutSet => {
            if !has(StoreCapability::TxOutSet) {
                return Answerable::Absent;
            }
            match head_capabilities.contains(HeadCapability::TxOutSet) {
                true => Answerable::ToHeight(tip),
                false => Answerable::NotAnswerable,
            }
        }
        // The store's effects to its tip, the head's above it; the validator
        // where either half is missing.
        ChainCapability::AddressHistory => merged(
            StoreCapability::TransparentHistory,
            HeadCapability::TransparentHistory,
        ),
        // The store's tree to its tip, the head's above it. No validator
        // answers it.
        ChainCapability::HistoryTree => {
            if !local(StoreCapability::HistoryTree, HeadCapability::HistoryTree) {
                return Answerable::Absent;
            }
            match coverage.contiguous() {
                true => Answerable::ToHeight(tip),
                false => Answerable::NotAnswerable,
            }
        }
    }
}

impl<Store, Head, Source> ChainView for ChainViewComposer<Store, Head, Source>
where
    Store: ChainStoreService<
        Reader: TreeRootsIndex + StoreCompactBlockRead + TransactionIndex + TreeStateIndex,
    >,
    Head: ChainHeadBlockService<
        Snapshot: ChainHeadTransactionService
                      + ChainHeadTreeStateService
                      + ChainHeadCompactBlockService,
    >,
    Source: ChainViewSource,
{
    type Snapshot = ComposerSnapshot<Store::Reader, Head::Snapshot, Source>;

    fn snapshot(&self) -> Self::Snapshot {
        ChainViewComposer::snapshot(self)
    }

    fn subscribe_tip(&self) -> watch::Receiver<ChainStateEpoch> {
        self.head.subscribe_updates()
    }

    fn serviceability(&self) -> ServiceabilityManifest {
        self.manifest(self.store.reader().capabilities())
    }
}

/// Assembles a chain view that offers less than its tiers could.
///
/// Starts at [`ServedCapabilities::CORE`] and takes the optional capabilities
/// by name.
///
/// # The methods are type-gated
///
/// Each `serving_*` method exists **only** when both tiers can supply its half.
/// `serving_spend_status` requires the store's reader to implement
/// [`SpentOutputIndex`] and the head's snapshot to implement
/// [`ChainHeadTransactionService`]; a composition missing either does not have
/// the method, so the advertisement cannot be made.
///
/// That is the property worth having. A runtime check would let a deployment
/// advertise a capability, fail every read of it, and look like a fault rather
/// than a misconfiguration — and it would be discovered by a client, in
/// production, rather than by the compiler.
///
/// It is a floor, not a ceiling. Naming a capability offers it; whether it is
/// *answerable*, and to what height, is still decided by the manifest from live
/// coverage and the store's runtime index set. A deployment can offer spend
/// status and have the manifest report `NotAnswerable` while the store is still
/// building.
pub struct ChainViewComposerBuilder<Store, Head, Source> {
    store: Store,
    head: Head,
    source: Arc<Source>,
    config: ChainViewConfig,
    served: ServedCapabilities,
}

impl<Store, Head, Source> ChainViewComposerBuilder<Store, Head, Source>
where
    Store: ChainStoreService,
    Head: ChainHeadBlockService,
    Source: ChainViewSource,
{
    /// Uses this configuration rather than the default.
    pub fn with_config(mut self, config: ChainViewConfig) -> Self {
        self.config = config;
        self
    }

    /// Offers spend status: whether an outpoint is spent, and by what.
    ///
    /// A merge, so both tiers must supply their half — the store for spends
    /// below the seam, the head for spends inside the window.
    pub fn serving_spend_status(mut self) -> Self
    where
        Store::Reader: SpentOutputIndex,
        Head::Snapshot: ChainHeadTransactionService,
    {
        self.served = self.served.with(ChainCapability::SpendStatus);
        self
    }

    /// Offers previous outputs: the output an outpoint names, value and
    /// script. A merge like spend status: the store's I-03 + I-04 below the
    /// seam, the window's blocks above it.
    pub fn serving_prevouts(mut self) -> Self
    where
        Store::Reader: SpentOutputIndex,
        Head::Snapshot: ChainHeadTransactionService,
    {
        self.served = self.served.with(ChainCapability::Prevouts);
        self
    }

    /// Offers the unspent transparent output set's running totals at the tip.
    ///
    /// A merge like spend status: the store's accumulator extended by what the
    /// window created and spent, resolved through the store's spend indexes.
    pub fn serving_txout_set(mut self) -> Self
    where
        Store::Reader: TxOutSetIndex + SpentOutputIndex + TransactionIndex,
        Head::Snapshot: ChainHeadTxOutSetService,
    {
        self.served = self.served.with(ChainCapability::TxOutSet);
        self
    }

    /// Offers transparent address history.
    ///
    /// A merge like spend status: the store's finalised effects joined with the
    /// window's recent ones.
    pub fn serving_address_history(mut self) -> Self
    where
        Store::Reader: zaino_chain_store::TransparentHistoryIndex,
        Head::Snapshot: zaino_chain_head::ChainHeadTransparentHistoryService,
    {
        self.served = self.served.with(ChainCapability::AddressHistory);
        self
    }

    /// Offers the chain history tree: the store's to its tip, the head's above.
    pub fn serving_history_tree(mut self) -> Self
    where
        Store::Reader: HistoryTreeIndex,
        Head::Snapshot: ChainHeadHistoryTreeService,
    {
        self.served = self.served.with(ChainCapability::HistoryTree);
        self
    }

    /// The chain view.
    pub fn build(self) -> ChainViewComposer<Store, Head, Source> {
        ChainViewComposer::assembled(self.store, self.head, self.source, self.config, self.served)
    }
}

/// A chain view pinned to one tip.
pub struct ComposerSnapshot<Reader, HeadSnapshot, Source> {
    reader: Reader,
    head: Arc<HeadSnapshot>,
    /// What each provider covers, captured with the tiers themselves.
    coverage: Coverage,
    /// What this deployment offers. The same set the manifest reports from, so
    /// a read cannot answer something the manifest called absent.
    served: ServedCapabilities,
    /// The anchor's absolute chainwork, resolved at most once.
    ///
    /// Shared across clones rather than copied: a clone is the same pinned
    /// view, so it is the same answer, and resolving it costs a store read.
    /// The inner `None` — the store has not built as far as the anchor — is
    /// cached like any other answer, because coverage is pinned too and so
    /// cannot become resolvable within one snapshot.
    chainwork_offset: Arc<tokio::sync::OnceCell<AnchorChainWork>>,
    fetch: fetch::Fetcher<Source>,
    config: Arc<ChainViewConfig>,
    /// The view's frame cache, shared by every snapshot.
    #[cfg(feature = "frames")]
    frames: Arc<frames::FrameCache>,
}

/// Cloning shares the providers rather than duplicating them.
///
/// Hand-written: the derive would demand `HeadSnapshot: Clone` and
/// `Source: Clone`, which is what the `Arc`s exist to avoid. Cheap enough that
/// a stream can own a clone, which is what makes a returned stream `'static`.
impl<Reader: Clone, HeadSnapshot, Source> Clone for ComposerSnapshot<Reader, HeadSnapshot, Source> {
    fn clone(&self) -> Self {
        Self {
            reader: self.reader.clone(),
            head: Arc::clone(&self.head),
            coverage: self.coverage,
            served: self.served,
            chainwork_offset: Arc::clone(&self.chainwork_offset),
            fetch: self.fetch.clone(),
            config: Arc::clone(&self.config),
            #[cfg(feature = "frames")]
            frames: Arc::clone(&self.frames),
        }
    }
}

impl<Reader, HeadSnapshot, Source> core::fmt::Debug
    for ComposerSnapshot<Reader, HeadSnapshot, Source>
{
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ComposerSnapshot")
            .field("coverage", &self.coverage)
            .finish_non_exhaustive()
    }
}

/// A store failure, classified for a consumer.
pub(crate) fn store_err(error: ChainStoreError) -> ChainViewError {
    match error {
        ChainStoreError::NotReady => {
            ChainViewError::Transient(String::from("finalised store is not ready"))
        }
        ChainStoreError::Unavailable(index) => ChainViewError::NotBuilt(match index {
            zaino_chain_store::StoreCapability::CompactBlocks => {
                "the store does not build the compact-block index"
            }
            zaino_chain_store::StoreCapability::SpentOutputs => {
                "the store does not build the spent-output index"
            }
            zaino_chain_store::StoreCapability::TxOutSet => {
                "the store does not build the txout-set accumulator"
            }
            _ => "the store does not build a required index",
        }),
        // Coverage decides which provider answers *before* asking, so either of
        // these means it chose wrongly — a fault here, not a condition there.
        // Reporting them as not built would make a routing bug look like
        // a store that has not caught up, which happens often enough that
        // nobody would look twice.
        other @ (ChainStoreError::AboveWatermark { .. } | ChainStoreError::InvalidRange { .. }) => {
            ChainViewError::Fatal(format!("chain view routed a read wrongly: {other}"))
        }
        // the query is too broad, as the validator refuses over its cap
        other @ ChainStoreError::TooManyRows { .. } => ChainViewError::Rejected(other.to_string()),
        other => ChainViewError::Fatal(other.to_string()),
    }
}

/// A chain-head failure, classified for a consumer: a capability the head
/// does not build is not built; a failed extension or read is a fault.
pub(crate) fn head_err(error: ChainHeadError) -> ChainViewError {
    match error {
        ChainHeadError::NotBuilt { .. } => {
            ChainViewError::NotBuilt("the chain head does not build this capability")
        }
        other @ ChainHeadError::TooManyRows { .. } => ChainViewError::Rejected(other.to_string()),
        other => ChainViewError::Fatal(other.to_string()),
    }
}

/// A chain-head block's work made absolute, given the anchor's chainwork.
///
/// `None` when the anchor's chainwork is unknown, and also on overflow — which
/// no real chain reaches, and which is reported absent rather than wrong for
/// the same reason every other unknown is.
fn rebase(anchor: AnchorChainWork, block: &ChainHeadBlock) -> Option<AbsoluteChainWork> {
    let relative = u128::from(block.work);
    let absolute = match anchor {
        AnchorChainWork::Known(anchor) => core::num::NonZeroU128::from(anchor)
            .get()
            .checked_add(relative)?,
        AnchorChainWork::Unknown => return None,
    };
    core::num::NonZeroU128::new(absolute).map(AbsoluteChainWork::new)
}

/// The absolute chainwork of the chain head's anchor.
#[derive(Debug, Clone, Copy)]
enum AnchorChainWork {
    /// The anchor's absolute chainwork, read from the store.
    Known(AbsoluteChainWork),
    /// The store has not built up to the anchor yet.
    Unknown,
}

/// This deployment does not offer `capability`. The manifest reports the same
/// capabilities as [`Absent`](crate::Answerable::Absent), so a consumer that
/// checked first never reaches this.
fn withheld(capability: ChainCapability) -> ChainViewError {
    ChainViewError::NotServed(capability)
}

/// The chain view cannot cover a height from any provider.
fn uncoverable() -> ChainViewError {
    ChainViewError::ValidatorDisabled("no provider covers this height")
}

impl<Reader, HeadSnapshot, Source> ComposerSnapshot<Reader, HeadSnapshot, Source> {
    /// A read that needs the store, which holds nothing: not built when it is
    /// disabled, else still building.
    fn store_missing(&self, what: &'static str) -> ChainViewError {
        match self.config.store_enabled {
            false => ChainViewError::NotBuilt(what),
            true => self.store_gap(what),
        }
    }

    /// A read the store has not yet built far enough for.
    fn store_gap(&self, what: &'static str) -> ChainViewError {
        ChainViewError::Building {
            what,
            store_tip: self.coverage.store_top,
        }
    }
}

impl<Reader, HeadSnapshot, Source> ComposerSnapshot<Reader, HeadSnapshot, Source>
where
    HeadSnapshot: ChainHeadSnapshot,
{
    /// The block the chain head holds at `height`, if it holds one.
    fn head_block(&self, height: Height) -> Option<&ChainHeadBlock> {
        self.head.best_block_by_height(height)
    }
}

impl<Reader, HeadSnapshot, Source> ComposerSnapshot<Reader, HeadSnapshot, Source>
where
    Reader: ChainStoreReader,
    HeadSnapshot: ChainHeadSnapshot,
{
    /// A chain-head block's work, made absolute.
    ///
    /// The chain head counts work from the block above its anchor, and the
    /// anchor's chainwork includes the anchor itself, so this is one addition:
    ///
    /// ```text
    /// absolute(B) = chainwork(anchor) + work(B)
    /// ```
    ///
    /// `None` when the anchor's chainwork is not known, which is the honest
    /// answer rather than a made-up value: see [`ChainBlock::chainwork`].
    ///
    /// Correct for a competing block as well as a canonical one. Every block
    /// the head retains accumulates from the same anchor, and a competing
    /// block's chainwork is a real quantity — it is what makes one branch
    /// heavier than another.
    async fn absolute_chainwork(
        &self,
        block: &ChainHeadBlock,
    ) -> Result<Option<AbsoluteChainWork>> {
        Ok(rebase(self.chainwork_offset().await?, block))
    }

    /// The absolute chainwork of the chain head's anchor.
    ///
    /// Read from the store, because the store is the only provider whose
    /// coverage reaches genesis and so the only one that can know a cumulative
    /// quantity. `None` while it has not built that far: there is no correct
    /// value to serve until then.
    ///
    /// Resolved at most once per snapshot and shared by every read and every
    /// clone.
    ///
    /// Looking the anchor up by height is sound: the store is append-only, so
    /// it never holds a different block at a height it has already built.
    /// `rewind_to` is a repair path with no caller outside the store.
    async fn chainwork_offset(&self) -> Result<AnchorChainWork> {
        self.chainwork_offset
            .get_or_try_init(|| async {
                let anchor = self.coverage.work_anchor;

                if self
                    .coverage
                    .store_top
                    .is_none_or(|top| top < anchor.height)
                {
                    return Ok(AnchorChainWork::Unknown);
                }

                Ok(self
                    .reader
                    .chainwork(anchor.height)
                    .await
                    .map_err(store_err)?
                    .map_or(AnchorChainWork::Unknown, AnchorChainWork::Known))
            })
            .await
            .copied()
    }
}

impl<Reader, HeadSnapshot, Source> stream::Coverable
    for ComposerSnapshot<Reader, HeadSnapshot, Source>
{
    fn coverage(&self) -> Coverage {
        self.coverage
    }

    fn chunk_budget_bytes(&self) -> usize {
        self.config.chunk_budget_bytes
    }
}

// ***** Chain shape *****

impl<Reader, HeadSnapshot, Source> ChainViewSnapshot
    for ComposerSnapshot<Reader, HeadSnapshot, Source>
where
    Reader: ChainStoreReader
        + TreeRootsIndex
        + StoreCompactBlockRead
        + TransactionIndex
        + TreeStateIndex,
    HeadSnapshot:
        ChainHeadTransactionService + ChainHeadTreeStateService + ChainHeadCompactBlockService,
    Source: ChainViewSource,
{
    fn tip(&self) -> BlockRef {
        self.head.best_tip()
    }

    fn epoch(&self) -> ChainStateEpoch {
        self.head.epoch()
    }

    fn serviceable_range(&self) -> ServiceableRange {
        ServiceableRange {
            finalised_tip: self.coverage.store_top,
            tip: self.coverage.chain_tip(),
            gap_from: self.coverage.gap_from(),
        }
    }
}

impl<Reader, HeadSnapshot, Source> ForkReconcile for ComposerSnapshot<Reader, HeadSnapshot, Source>
where
    Reader: ChainStoreReader + TreeRootsIndex + StoreCompactBlockRead,
    HeadSnapshot: ChainHeadCompactBlockService,
    Source: ChainViewSource,
{
    fn chain_tips(&self) -> Vec<ChainTip> {
        self.head.chain_tips()
    }

    async fn fork_point(&self, locator: &Locator) -> Result<Option<BlockRef>> {
        for hash in locator.hashes() {
            if self.head.block_by_hash(hash).is_some() {
                match self.head.find_fork_point(hash) {
                    Some(fork) => return Ok(Some(fork)),
                    None => continue,
                }
            }
            if self.coverage.store_top.is_some() {
                if let Some(height) = self.reader.block_height(*hash).await.map_err(store_err)? {
                    return Ok(Some(BlockRef {
                        hash: *hash,
                        height,
                    }));
                }
            }
        }
        Ok(None)
    }

    fn stream_blocks_to_tip(
        &self,
        from: Height,
    ) -> impl Stream<Item = Result<Vec<ChainBlock>>> + Send + use<Reader, HeadSnapshot, Source>
    {
        let end = self
            .coverage
            .chain_tip()
            .unwrap_or(Height::GENESIS)
            .max(from);
        self.stream_blocks(from, end)
    }
}

// ***** Blocks *****

impl<Reader, HeadSnapshot, Source> BlockRead for ComposerSnapshot<Reader, HeadSnapshot, Source>
where
    Reader: ChainStoreReader + TreeRootsIndex + StoreCompactBlockRead,
    HeadSnapshot: ChainHeadCompactBlockService,
    Source: ChainViewSource,
{
    async fn block_hash(&self, height: Height) -> Result<Option<BlockHash>> {
        match self
            .coverage
            .provider_at(height)
            .map_err(|()| uncoverable())?
        {
            None => Ok(None),
            Some(Provider::Store) => self.reader.block_hash(height).await.map_err(store_err),
            Some(Provider::Head) => Ok(self.head_block(height).map(ChainHeadBlock::hash)),
            Some(Provider::Source) => Ok(self
                .fetch
                .block_at(height)
                .await?
                .map(|(block, _)| block.header.hash)),
        }
    }

    async fn block_height(&self, hash: BlockHash) -> Result<Option<Height>> {
        // Id-addressed: there is no height to select a provider with, so ask
        // the providers that index by hash and then the validator.
        //
        // The chain head first — an in-memory lookup where the store's is a
        // disk read, and the only provider retaining competing branches, so the
        // only one that can tell a canonical block from an orphaned one.
        if let Some(block) = self.head.block_by_hash(&hash) {
            return Ok(self
                .head
                .is_on_best_chain(block.reference)
                .then(|| block.height()));
        }

        if self.coverage.store_top.is_some() {
            if let Some(height) = self.reader.block_height(hash).await.map_err(store_err)? {
                return Ok(Some(height));
            }
        }

        // Neither holds it. During catch-up that is the ordinary case for any
        // historical hash, so ask the validator rather than reporting a block
        // that plainly exists as absent.
        //
        // The validator answers against its own best chain, so its answer
        // stands only at a height no provider pins: a covered height holds a
        // different block in this view, and one above the tip is not in it.
        if !self.fetch.enabled() {
            return Ok(None);
        }
        let Some(header) = self.fetch.block_header(hash).await? else {
            return Ok(None);
        };
        let canonical = header.confirmations != BlockConfirmations::NotInBestChain;
        let unpinned = matches!(
            self.coverage.provider_at(header.height),
            Ok(Some(Provider::Source))
        );
        Ok((canonical && unpinned).then_some(header.height))
    }

    async fn block(&self, at: BlockId) -> Result<Option<ChainBlock>> {
        let height = match at {
            BlockId::Height(height) => height,
            BlockId::Hash(hash) => {
                // The chain head can answer for a competing block, which no
                // height names — so try it before resolving. A best-chain
                // block resolves by height, to the provider that covers it.
                if let Some(block) = self
                    .head
                    .block_by_hash(&hash)
                    .filter(|block| !self.head.is_on_best_chain(block.reference))
                {
                    let chainwork = self.absolute_chainwork(block).await?;
                    return self.head_chain_block(block, chainwork).map(Some);
                }
                match self.block_height(hash).await? {
                    Some(height) => height,
                    None => return Ok(None),
                }
            }
        };

        match self
            .coverage
            .provider_at(height)
            .map_err(|()| uncoverable())?
        {
            None => Ok(None),
            Some(Provider::Store) => Ok(self
                .blocks_from(Provider::Store, vec![height])
                .await?
                .into_iter()
                .next()),
            Some(Provider::Head) => match self.head_block(height) {
                None => Ok(None),
                Some(block) => {
                    let chainwork = self.absolute_chainwork(block).await?;
                    self.head_chain_block(block, chainwork).map(Some)
                }
            },
            // The validator reports no work through this path, so there is
            // nothing to rebase and nothing to serve.
            Some(Provider::Source) => Ok(self
                .fetch
                .block_at(height)
                .await?
                .map(|(block, roots)| ChainBlock::from_parsed(&block, roots, None))),
        }
    }

    async fn block_header(&self, at: BlockId) -> Result<Option<BlockHeader>> {
        // A store-covered height needs only the headers index.
        if let BlockId::Height(height) = at {
            if let Ok(Some(Provider::Store)) = self.coverage.provider_at(height) {
                return Ok(self
                    .reader
                    .headers_chunk(height, height)
                    .await
                    .map_err(store_err)?
                    .into_iter()
                    .next()
                    .map(|stored| stored.header));
            }
        }
        Ok(self.block(at).await?.map(|block| block.header))
    }

    fn stream_headers(
        &self,
        start: Height,
        end: Height,
    ) -> impl Stream<Item = Result<Vec<BlockHeader>>> + Send + use<Reader, HeadSnapshot, Source>
    {
        stream::walk(
            self.clone(),
            start,
            end,
            move |snapshot, segment, heights| {
                Box::pin(async move { snapshot.headers_from(segment.provider, heights).await })
            },
        )
    }

    async fn raw_block(&self, at: BlockId) -> Result<Option<Vec<u8>>> {
        match at {
            BlockId::Height(height) => match self
                .coverage
                .provider_at(height)
                .map_err(|()| uncoverable())?
            {
                None => Ok(None),
                Some(provider) => Ok(self
                    .raw_blocks_from(provider, vec![height])
                    .await?
                    .into_iter()
                    .next()),
            },
            BlockId::Hash(hash) => {
                self.fetch
                    .require("raw blocks need the validator, which is disabled")?;
                fetch::miss(self.fetch.source().get_raw_block_by_hash(hash).await)
            }
        }
    }

    fn stream_blocks(
        &self,
        start: Height,
        end: Height,
    ) -> impl Stream<Item = Result<Vec<ChainBlock>>> + Send + use<Reader, HeadSnapshot, Source>
    {
        stream::walk(
            self.clone(),
            start,
            end,
            move |snapshot, segment, heights| {
                Box::pin(async move { snapshot.blocks_from(segment.provider, heights).await })
            },
        )
    }

    fn stream_raw_blocks(
        &self,
        start: Height,
        end: Height,
    ) -> impl Stream<Item = Result<Vec<Vec<u8>>>> + Send + use<Reader, HeadSnapshot, Source> {
        stream::walk(
            self.clone(),
            start,
            end,
            move |snapshot, segment, heights| {
                Box::pin(async move { snapshot.raw_blocks_from(segment.provider, heights).await })
            },
        )
    }
}

// ***** Per-provider batch reads, shared by the point and range paths *****

impl<Reader, HeadSnapshot, Source> ComposerSnapshot<Reader, HeadSnapshot, Source>
where
    Reader: ChainStoreReader,
    HeadSnapshot: ChainHeadSnapshot,
    Source: ChainViewSource,
{
    /// The hash this snapshot holds at `height`, or `None` where no local
    /// provider covers it.
    async fn pinned_hash(&self, provider: Provider, height: Height) -> Result<Option<BlockHash>> {
        let hash = match provider {
            Provider::Source => return Ok(None),
            Provider::Store => self.reader.block_hash(height).await.map_err(store_err)?,
            Provider::Head => self.head_block(height).map(ChainHeadBlock::hash),
        };
        hash.map(Some).ok_or_else(|| unpinned(height))
    }

    /// Consensus bytes for a run of heights, pinned to this snapshot.
    ///
    /// No provider retains consensus bytes, so the validator serves them all.
    /// Where a local provider covers the run, each block is fetched by the hash
    /// this snapshot holds at that height, so a reorg since the snapshot was
    /// taken cannot substitute a block the snapshot never saw.
    async fn raw_blocks_from(
        &self,
        provider: Provider,
        heights: Vec<Height>,
    ) -> Result<Vec<Vec<u8>>> {
        self.fetch
            .require("raw blocks need the validator, which is disabled")?;
        if provider == Provider::Source {
            return self.fetch.fill_raw_blocks(heights).await;
        }
        let mut hashes = Vec::with_capacity(heights.len());
        for height in heights {
            hashes.push(
                self.pinned_hash(provider, height)
                    .await?
                    .ok_or_else(|| unpinned(height))?,
            );
        }

        let expected = hashes.len();
        let blocks = self.fetch.fill_raw_blocks_by_hash(hashes).await?;
        if blocks.len() != expected {
            return Err(ChainViewError::Transient(String::from(
                "the validator no longer serves a block this snapshot pins; retry with a fresh snapshot",
            )));
        }
        Ok(blocks)
    }
}

/// The store's indexes answered a run with different blocks or lengths.
fn disagreeing_indexes(first: Height, last: Height) -> ChainViewError {
    ChainViewError::Fatal(format!(
        "the store's headers, compact transactions and tree roots disagree over {first}..={last}"
    ))
}

/// Coverage named a local provider for a height it holds no block at.
fn unpinned(height: Height) -> ChainViewError {
    ChainViewError::Fatal(format!(
        "chain view routed height {height} to a provider holding no block there"
    ))
}

impl<Reader, HeadSnapshot, Source> ComposerSnapshot<Reader, HeadSnapshot, Source>
where
    Reader: ChainStoreReader + TreeRootsIndex + StoreCompactBlockRead,
    HeadSnapshot: ChainHeadCompactBlockService,
    Source: ChainViewSource,
{
    /// Indexed blocks for a run of heights, from one provider.
    /// The headers at `heights`: a store run needs only the headers index.
    async fn headers_from(
        &self,
        provider: Provider,
        heights: Vec<Height>,
    ) -> Result<Vec<BlockHeader>> {
        match (provider, heights.first().copied(), heights.last().copied()) {
            (Provider::Store, Some(first), Some(last)) => Ok(self
                .reader
                .headers_chunk(first, last)
                .await
                .map_err(store_err)?
                .into_iter()
                .map(|stored| stored.header)
                .collect()),
            _ => Ok(self
                .blocks_from(provider, heights)
                .await?
                .into_iter()
                .map(|block| block.header)
                .collect()),
        }
    }

    async fn blocks_from(
        &self,
        provider: Provider,
        heights: Vec<Height>,
    ) -> Result<Vec<ChainBlock>> {
        let (Some(first), Some(last)) = (heights.first().copied(), heights.last().copied()) else {
            return Ok(Vec::new());
        };
        match provider {
            // Three index reads joined by height: the headers with their work,
            // every transaction in compact form, the roots after each block.
            // Coverage routes only heights the store held when the snapshot
            // was taken, so none of the three is truncated, and a run that
            // disagrees with itself is a damaged store, not a race.
            Provider::Store => {
                let headers = self
                    .reader
                    .headers_chunk(first, last)
                    .await
                    .map_err(store_err)?;
                let compact = self
                    .reader
                    .compact_chunk(first, last, PoolFilter::all())
                    .await
                    .map_err(store_err)?;
                let roots = self
                    .reader
                    .tree_roots_chunk(first, last)
                    .await
                    .map_err(store_err)?;
                if headers.len() != compact.len() || headers.len() != roots.len() {
                    return Err(disagreeing_indexes(first, last));
                }
                headers
                    .into_iter()
                    .zip(compact)
                    .zip(roots)
                    .map(|((stored, compact), tree_roots)| {
                        if compact.hash != stored.header.hash
                            || compact.height != u32::from(stored.header.height)
                        {
                            return Err(disagreeing_indexes(first, last));
                        }
                        Ok(ChainBlock {
                            header: stored.header,
                            transactions: compact.transactions,
                            tree_roots,
                            chainwork: Some(stored.chainwork),
                            size: stored.size,
                        })
                    })
                    .collect()
            }
            Provider::Head => {
                // Resolved once for the run rather than per block: it is the
                // same anchor for every block in the window.
                let offset = self.chainwork_offset().await?;
                self.head
                    .best_chain_blocks(first, last)
                    .map_err(|error| ChainViewError::Fatal(error.to_string()))?
                    .map(|block| self.head_chain_block(block, rebase(offset, block)))
                    .collect::<Result<Vec<_>>>()
                    .and_then(|blocks| whole_run(&heights, blocks))
            }
            // The validator reports no work through this path, so there is
            // nothing to rebase and nothing to serve.
            Provider::Source => Ok(self
                .fetch
                .fill_blocks(heights)
                .await?
                .into_iter()
                .map(|(block, roots)| ChainBlock::from_parsed(&block, roots, None))
                .collect()),
        }
    }
}

impl<Reader, HeadSnapshot, Source> ComposerSnapshot<Reader, HeadSnapshot, Source>
where
    HeadSnapshot: ChainHeadCompactBlockService,
{
    /// A window block's compact transactions from the head's I-05 fold,
    /// fees included; `None` where the fold does not cover it (not built, or
    /// at or below its root), and the block is projected instead.
    fn head_compact(
        &self,
        block: &ChainHeadBlock,
        pools: PoolFilter,
    ) -> Result<Option<Vec<PreIndexCompactTx>>> {
        match self.head.compact_transactions(&block.hash(), pools) {
            Ok(transactions) => Ok(transactions),
            Err(ChainHeadError::NotBuilt { .. } | ChainHeadError::Failed { .. }) => Ok(None),
            Err(error) => Err(head_err(error)),
        }
    }

    /// A window block as an indexed block, its transactions the fold's where
    /// it covers the block.
    fn head_chain_block(
        &self,
        block: &ChainHeadBlock,
        chainwork: Option<AbsoluteChainWork>,
    ) -> Result<ChainBlock> {
        let parsed = ChainBlock::from_parsed(&block.block, block.tree_roots.clone(), chainwork);
        Ok(match self.head_compact(block, PoolFilter::all())? {
            Some(transactions) => ChainBlock {
                transactions,
                ..parsed
            },
            None => parsed,
        })
    }
}

impl<Reader, HeadSnapshot, Source> ComposerSnapshot<Reader, HeadSnapshot, Source>
where
    Reader: ChainStoreReader + StoreCompactBlockRead,
    HeadSnapshot: ChainHeadCompactBlockService,
    Source: ChainViewSource,
{
    /// Compact blocks for a run of heights, from one provider.
    async fn compact_from(
        &self,
        provider: Provider,
        heights: Vec<Height>,
        pools: zaino_chain_store::PoolFilter,
    ) -> Result<Vec<CompactBlock>> {
        let (Some(first), Some(last)) = (heights.first().copied(), heights.last().copied()) else {
            return Ok(Vec::new());
        };
        match provider {
            // The filter is pushed into the store's read, where it decides
            // which row families decode at all.
            Provider::Store => self
                .reader
                .compact_chunk(first, last, pools)
                .await
                .map_err(store_err),
            Provider::Head => self
                .head
                .best_chain_blocks(first, last)
                .map_err(|error| ChainViewError::Fatal(error.to_string()))?
                .map(|block| {
                    let header = &block.block.header;
                    let transactions = match self.head_compact(block, pools)? {
                        Some(transactions) => transactions,
                        None => block
                            .block
                            .transactions()
                            .iter()
                            .map(|tx| PreIndexCompactTx::from(tx).filtered(pools))
                            .collect(),
                    };
                    Ok(CompactBlock {
                        hash: header.hash,
                        prev_hash: header.prev_hash,
                        height: u32::from(header.height),
                        time: header.time,
                        bits: header.bits,
                        transactions,
                        chain_metadata: stream::metadata_from_roots(&block.tree_roots),
                    })
                })
                .collect::<Result<Vec<_>>>()
                .and_then(|blocks| whole_run(&heights, blocks)),
            Provider::Source => self.fetch.fill_compact(heights, pools).await,
        }
    }
}

/// `blocks` if the chain head answered every one of `heights`. Its range
/// read skips a height it does not hold: a short run is a fault, never an
/// answer with blocks missing.
fn whole_run<T>(heights: &[Height], blocks: Vec<T>) -> Result<Vec<T>> {
    if blocks.len() == heights.len() {
        return Ok(blocks);
    }
    Err(ChainViewError::Fatal(format!(
        "the chain head holds {} of the {} blocks from {:?} to {:?} that coverage routed to it",
        blocks.len(),
        heights.len(),
        heights.first(),
        heights.last(),
    )))
}

// ***** Compact blocks *****

impl<Reader, HeadSnapshot, Source> CompactBlockRead
    for ComposerSnapshot<Reader, HeadSnapshot, Source>
where
    Reader: ChainStoreReader + StoreCompactBlockRead,
    HeadSnapshot: ChainHeadCompactBlockService,
    Source: ChainViewSource,
{
    async fn compact_block(
        &self,
        height: Height,
        pools: zaino_chain_store::PoolFilter,
    ) -> Result<Option<CompactBlock>> {
        match self
            .coverage
            .provider_at(height)
            .map_err(|()| uncoverable())?
        {
            None => Ok(None),
            Some(provider) => Ok(self
                .compact_from(provider, vec![height], pools)
                .await?
                .into_iter()
                .next()),
        }
    }

    fn stream_compact(
        &self,
        start: Height,
        end: Height,
        pools: zaino_chain_store::PoolFilter,
    ) -> impl Stream<Item = Result<Vec<CompactBlock>>> + Send + use<Reader, HeadSnapshot, Source>
    {
        stream::walk_sized(
            self.clone(),
            start,
            end,
            move |snapshot, segment, heights| {
                Box::pin(async move {
                    snapshot
                        .compact_from(segment.provider, heights, pools)
                        .await
                })
            },
            |blocks| blocks.iter().map(stream::approx_size).sum(),
        )
    }
}

// ***** Transactions *****

impl<Reader, HeadSnapshot, Source> TransactionRead
    for ComposerSnapshot<Reader, HeadSnapshot, Source>
where
    Reader: ChainStoreReader + TransactionIndex,
    HeadSnapshot: ChainHeadSnapshot + ChainHeadTransactionService,
    Source: ChainViewSource,
{
    async fn raw_transaction(
        &self,
        txid: TransactionId,
        verbosity: TransactionVerbosity,
    ) -> Result<Option<TransactionAnswer>> {
        self.fetch
            .require("raw transactions need the validator, which is disabled")?;
        if !self.local_locations(txid).await?.is_empty() {
            let source = self.fetch.source();
            return fetch::miss(source.get_transaction(txid, verbosity).await);
        }
        // the object that places it in the hole carries its bytes too
        Ok(self
            .mined_in_gap(txid)
            .await?
            .map(|(object, _)| match verbosity {
                TransactionVerbosity::Raw => TransactionAnswer::Raw(object.hex),
                TransactionVerbosity::Object => TransactionAnswer::Object(Box::new(object)),
            }))
    }

    async fn transaction_locations(&self, txid: TransactionId) -> Result<TransactionLocations> {
        let mut locations = self.local_locations(txid).await?;
        if locations.best_chain.is_some() {
            return Ok(locations);
        }
        // A hole between the providers (no store, or one still building) is
        // the validator's: a transaction it mined there is placed by its block.
        let Some((_, height)) = self.mined_in_gap(txid).await? else {
            return Ok(locations);
        };
        let Some(block) = fetch::miss(self.fetch.source().get_block(height).await)? else {
            return Ok(locations);
        };
        locations.best_chain = (0u32..)
            .zip(block.transactions())
            .find(|(_, transaction)| transaction.txid == txid)
            .map(|(tx_index, _)| ChainTxPosition {
                block: BlockRef {
                    hash: block.header.hash,
                    height,
                },
                tx_index,
            });
        Ok(locations)
    }
}

impl<Reader, HeadSnapshot, Source> ComposerSnapshot<Reader, HeadSnapshot, Source>
where
    Reader: ChainStoreReader + TransactionIndex,
    HeadSnapshot: ChainHeadSnapshot + ChainHeadTransactionService,
    Source: ChainViewSource,
{
    /// The validator's object for `txid` and its height, where the validator
    /// mined it at a height no local provider holds.
    async fn mined_in_gap(
        &self,
        txid: TransactionId,
    ) -> Result<Option<(TransactionVerbose, Height)>> {
        if self.coverage.gap_from().is_none() || !self.coverage.source_fills {
            return Ok(None);
        }
        let source = self.fetch.source();
        let asked = source
            .get_transaction(txid, TransactionVerbosity::Object)
            .await;
        let Some(TransactionAnswer::Object(object)) = fetch::miss(asked)? else {
            return Ok(None);
        };
        let TransactionLocation::BestChain(height) = object.location() else {
            return Ok(None);
        };
        Ok(matches!(
            self.coverage.provider_at(height),
            Ok(Some(Provider::Source))
        )
        .then_some((*object, height)))
    }

    /// Where the chain head and the store place `txid`.
    async fn local_locations(&self, txid: TransactionId) -> Result<TransactionLocations> {
        // The chain head answers first and answers most: it is the only
        // provider retaining competing branches, so the only source of the
        // non-best half.
        let recent = self.head.transaction_locations(&txid).map_err(head_err)?;
        let mut locations = TransactionLocations {
            best_chain: recent.best_chain.map(|at| ChainTxPosition {
                block: at.block,
                tx_index: at.tx_index,
            }),
            non_best_chain: recent
                .non_best_chain
                .into_iter()
                .map(|at| ChainTxPosition {
                    block: at.block,
                    tx_index: at.tx_index,
                })
                .collect(),
        };

        if locations.best_chain.is_some() {
            return Ok(locations);
        }

        // Below the window there is a single chain, so the store's
        // best-chain-only index is the whole answer for its range.
        if self.coverage.store_top.is_some() {
            if let Some(position) = self.reader.tx_position(&txid).await.map_err(store_err)? {
                // The store answers with a height; a position names a block, so
                // complete it with the hash at that height, which it must hold.
                let hash = self
                    .reader
                    .block_hash(position.height)
                    .await
                    .map_err(store_err)?
                    .ok_or_else(|| unpinned(position.height))?;
                locations.best_chain = Some(ChainTxPosition {
                    block: BlockRef {
                        hash,
                        height: position.height,
                    },
                    tx_index: position.tx_index,
                });
            }
        }
        Ok(locations)
    }
}

// ***** Commitment trees *****

impl<Reader, HeadSnapshot, Source> TreestateRead for ComposerSnapshot<Reader, HeadSnapshot, Source>
where
    Reader: ChainStoreReader + TreeStateIndex + TreeRootsIndex + StoreCompactBlockRead,
    HeadSnapshot: ChainHeadTreeStateService + ChainHeadCompactBlockService,
    Source: ChainViewSource,
{
    async fn treestate(&self, at: BlockId) -> Result<Option<Treestate>> {
        if let Some(local) = self.local_treestate(at).await? {
            return Ok(Some(local));
        }
        // The validator's answer: by the hash this snapshot pins where a
        // provider covers the height, by height only in a hole. The tree port
        // leaves each pool's root unset, so the roots are read by the
        // treestate's own hash and joined in.
        self.fetch
            .require("treestates need the validator, which is disabled")?;
        let source = self.fetch.source();
        let treestate = match at {
            BlockId::Hash(hash) => fetch::miss(source.get_treestate_by_hash(hash).await),
            BlockId::Height(height) => {
                let Some(provider) = self
                    .coverage
                    .provider_at(height)
                    .map_err(|()| uncoverable())?
                else {
                    return Ok(None);
                };
                match self.pinned_hash(provider, height).await? {
                    Some(hash) => fetch::miss(source.get_treestate_by_hash(hash).await),
                    None => fetch::miss(source.get_treestate(height).await),
                }
            }
        }?;
        let Some(mut treestate) = treestate else {
            return Ok(None);
        };
        let roots = fetch::miss(source.get_commitment_tree_roots(treestate.block_hash).await)?
            .ok_or_else(|| {
                ChainViewError::Transient(String::from(
                    "the validator no longer holds the block its treestate named",
                ))
            })?;
        treestate.sapling = with_root(treestate.sapling, roots.sapling);
        treestate.orchard = with_root(treestate.orchard, roots.orchard);
        treestate.ironwood = with_root(treestate.ironwood, roots.ironwood);
        Ok(Some(treestate))
    }

    async fn subtree_roots(
        &self,
        pool: ShieldedPool,
        start_index: SubtreeIndex,
        limit: Option<u16>,
    ) -> Result<Vec<SubtreeRoot>> {
        if let Some(local) = self.local_subtree_roots(pool, start_index, limit).await? {
            return Ok(local);
        }
        // The port's only domain error is an inactive pool, an invalid request.
        self.fetch
            .require("subtree roots need the validator, which is disabled")?;
        fetch::answered(
            self.fetch
                .source()
                .get_subtree_roots(pool, start_index, limit)
                .await,
        )
    }
}

impl<Reader, HeadSnapshot, Source> ComposerSnapshot<Reader, HeadSnapshot, Source>
where
    Reader: ChainStoreReader + TreeStateIndex + TreeRootsIndex + StoreCompactBlockRead,
    HeadSnapshot: ChainHeadTreeStateService + ChainHeadCompactBlockService,
    Source: ChainViewSource,
{
    /// Whether the store's trees to its tip and the head's above it cover the
    /// chain with nothing between them.
    fn local_trees(&self) -> bool {
        both_build(
            &self.config,
            self.reader.capabilities(),
            StoreCapability::TreeState,
            self.head.capabilities(),
            HeadCapability::TreeState,
        ) && self.coverage.contiguous()
    }

    /// The treestate from the store (at or below its tip) or the head (above
    /// it); `None` sends the read to the validator: the trees not built
    /// locally, or `at` names a block off this snapshot's best chain.
    async fn local_treestate(&self, at: BlockId) -> Result<Option<Treestate>> {
        if !self.local_trees() {
            return Ok(None);
        }
        let height = match at {
            BlockId::Height(height) => height,
            BlockId::Hash(hash) => match self.block_height(hash).await? {
                Some(height) => height,
                None => return Ok(None),
            },
        };
        let provider = match self.coverage.provider_at(height) {
            Ok(Some(provider @ (Provider::Store | Provider::Head))) => provider,
            _ => return Ok(None),
        };
        let Some(hash) = self.pinned_hash(provider, height).await? else {
            return Ok(None);
        };
        if matches!(at, BlockId::Hash(asked) if asked != hash) {
            return Ok(None);
        }
        let (time, roots) = match provider {
            Provider::Head => {
                let block = self.head_block(height).ok_or_else(|| unpinned(height))?;
                (block.block.header.time, block.tree_roots.clone())
            }
            _ => {
                let header = self
                    .reader
                    .headers_chunk(height, height)
                    .await
                    .map_err(store_err)?
                    .into_iter()
                    .next()
                    .ok_or_else(|| unpinned(height))?;
                let roots = self
                    .reader
                    .tree_roots_chunk(height, height)
                    .await
                    .map_err(store_err)?
                    .into_iter()
                    .next()
                    .ok_or_else(|| unpinned(height))?;
                (header.header.time, roots)
            }
        };
        let mut pools = Vec::with_capacity(ShieldedPool::ALL.len());
        for (pool, root) in
            ShieldedPool::ALL
                .into_iter()
                .zip([roots.sapling, roots.orchard, roots.ironwood])
        {
            let frontier = match provider {
                Provider::Head => self.head.pool_frontier(pool, height).map_err(head_err)?,
                _ => self
                    .reader
                    .pool_frontier(pool, height)
                    .await
                    .map_err(store_err)?,
            };
            let Some(frontier) = frontier else {
                return Ok(None);
            };
            pools.push(pool_treestate(frontier, root)?);
        }
        let [sapling, orchard, ironwood]: [Option<PoolTreestate>; 3] = pools
            .try_into()
            .map_err(|_| ChainViewError::Fatal("three pools expected".to_owned()))?;
        Ok(Some(Treestate {
            block_hash: hash,
            height,
            time,
            sapling,
            orchard,
            ironwood,
        }))
    }

    /// `pool`'s subtree roots from `start_index`: the store's, completed at
    /// or below its tip, then the head's above it. `None` sends the read to
    /// the validator: the trees not built locally, or the pool not active at
    /// the tip (the validator's refusal stays its own).
    async fn local_subtree_roots(
        &self,
        pool: ShieldedPool,
        start_index: SubtreeIndex,
        limit: Option<u16>,
    ) -> Result<Option<Vec<SubtreeRoot>>> {
        if !self.local_trees() {
            return Ok(None);
        }
        let tip = self.head.best_tip().height;
        match self.head.pool_frontier(pool, tip).map_err(head_err)? {
            None | Some(PoolFrontier::Absent) => return Ok(None),
            Some(_) => {}
        }
        let limit = limit.map_or(u64::MAX, u64::from);
        let mut roots = match self.coverage.store_top {
            Some(_) => self
                .reader
                .subtree_roots(pool, u64::from(start_index), limit)
                .await
                .map_err(store_err)?,
            None => Vec::new(),
        };
        let taken = u64::try_from(roots.len())
            .map_err(|_| ChainViewError::Fatal("subtree count overflowed".to_owned()))?;
        if let Some(remaining) = limit.checked_sub(taken).filter(|left| *left > 0) {
            let next = u64::from(start_index).saturating_add(taken);
            roots.extend(
                self.head
                    .subtree_roots(pool, next, remaining)
                    .map_err(head_err)?,
            );
        }
        Ok(Some(roots))
    }
}

/// Whether both halves build a capability: the store (enabled, with the
/// index) to its tip and the head above it. Shared by the manifest and the
/// reads, so what is advertised is what is answered.
fn both_build(
    config: &ChainViewConfig,
    store_capabilities: zaino_chain_store::StoreCapabilities,
    store: StoreCapability,
    head_capabilities: HeadCapabilities,
    head: HeadCapability,
) -> bool {
    config.store_enabled && store_capabilities.contains(store) && head_capabilities.contains(head)
}

/// One pool's treestate from its frontier and root; `None` for a pool not
/// active at the block.
fn pool_treestate(
    frontier: PoolFrontier,
    root: Option<zaino_primitives::types::TreeRootInfo>,
) -> Result<Option<PoolTreestate>> {
    let tree = match &frontier {
        PoolFrontier::Absent => return Ok(None),
        PoolFrontier::Empty => None,
        PoolFrontier::Frontier(frontier) => Some(frontier),
    };
    let final_state = legacy_tree_from_frontier(tree)
        .map_err(|error| ChainViewError::Fatal(format!("a stored frontier: {error}")))?;
    Ok(Some(PoolTreestate {
        final_root: root.map(|info| info.root),
        final_state,
    }))
}

/// A pool's treestate with its root filled in.
fn with_root(
    pool: Option<zaino_primitives::types::PoolTreestate>,
    root: Option<zaino_primitives::types::TreeRootInfo>,
) -> Option<zaino_primitives::types::PoolTreestate> {
    pool.map(|pool| zaino_primitives::types::PoolTreestate {
        final_root: root.map(|info| info.root),
        ..pool
    })
}

// ***** Optional capabilities *****
//
// Each is implemented only where its providers can supply it, so a deployment
// whose store lacks the backing index gets a view that genuinely does not have
// the trait — checked by the compiler rather than reported at runtime.

impl<Reader, HeadSnapshot, Source> SpendRead for ComposerSnapshot<Reader, HeadSnapshot, Source>
where
    Reader: ChainStoreReader + SpentOutputIndex,
    HeadSnapshot: ChainHeadSnapshot + ChainHeadTransactionService,
    Source: ChainViewSource,
{
    async fn outpoint_spenders(
        &self,
        outpoints: &[Outpoint],
        scope: ChainScope,
    ) -> Result<Vec<SpendStatus>> {
        if !self.served.contains(ChainCapability::SpendStatus) {
            return Err(withheld(ChainCapability::SpendStatus));
        }
        if self.coverage.store_top.is_none() {
            return Err(self.store_missing("spend status needs the finalised store"));
        }

        let finalised = self
            .reader
            .outpoint_spenders(outpoints)
            .await
            .map_err(store_err)?;

        if scope == ChainScope::Finalised {
            return Ok(finalised
                .into_iter()
                .map(|spender| match spender {
                    Some(spender) => stored_spender(spender),
                    None => SpendStatus::Unspent,
                })
                .collect());
        }

        // The validator runs no spend index, so a hole between the providers
        // cannot be filled and a full-chain answer spanning one would be
        // silently incomplete. Unlike a block read there is nothing to degrade
        // to, so refusing is the only honest option.
        if !self.coverage.contiguous() {
            return Err(
                self.store_gap("spend status cannot span the range the store has not built")
            );
        }

        // The recent window wins where it has an answer: an outpoint is spent
        // at most once on the best chain, so the two cannot disagree — but they
        // can be at different points in time, and the window is the later one.
        Ok(self
            .head
            .outpoint_spenders(outpoints)
            .map_err(head_err)?
            .into_iter()
            .zip(finalised)
            .map(|(recent, finalised)| match (recent, finalised) {
                (Some(spender), _) => SpendStatus::SpentBy {
                    txid: spender.txid,
                    input_index: spender.input_index,
                    list: spender.list,
                    height: spender.block.height,
                },
                (None, Some(spender)) => stored_spender(spender),
                (None, None) => SpendStatus::Unspent,
            })
            .collect())
    }
}

impl<Reader, HeadSnapshot, Source> PrevoutRead for ComposerSnapshot<Reader, HeadSnapshot, Source>
where
    Reader: ChainStoreReader + SpentOutputIndex,
    HeadSnapshot: ChainHeadSnapshot + ChainHeadTransactionService,
    Source: ChainViewSource,
{
    async fn previous_outputs(
        &self,
        outpoints: &[Outpoint],
    ) -> Result<Vec<Option<TransparentCoin>>> {
        if !self.served.contains(ChainCapability::Prevouts) {
            return Err(withheld(ChainCapability::Prevouts));
        }
        if self.coverage.store_top.is_none() {
            return Err(self.store_missing("previous outputs need the finalised store"));
        }
        // No validator index to fill a hole with, as for spend status.
        if !self.coverage.contiguous() {
            return Err(
                self.store_gap("previous outputs cannot span the range the store has not built")
            );
        }

        // The window first; what it does not create, the store.
        let mut found = outpoints
            .iter()
            .map(|outpoint| self.window_output(outpoint))
            .collect::<Result<Vec<_>>>()?;
        let below: Vec<Outpoint> = outpoints
            .iter()
            .zip(&found)
            .filter(|(_, found)| found.is_none())
            .map(|(outpoint, _)| *outpoint)
            .collect();
        let mut stored = self
            .reader
            .outputs_by_outpoint(&below)
            .await
            .map_err(store_err)?
            .into_iter();
        for slot in found.iter_mut().filter(|found| found.is_none()) {
            let output = stored.next().ok_or_else(|| {
                ChainViewError::Fatal(String::from(
                    "the store answered fewer outputs than it was asked for",
                ))
            })?;
            *slot = Some(output);
        }
        Ok(found.into_iter().map(Option::flatten).collect())
    }
}

impl<Reader, HeadSnapshot, Source> ComposerSnapshot<Reader, HeadSnapshot, Source>
where
    HeadSnapshot: ChainHeadSnapshot + ChainHeadTransactionService,
{
    /// The output `outpoint` names, where a best-chain block of the window
    /// creates it.
    fn window_output(&self, outpoint: &Outpoint) -> Result<Option<Option<TransparentCoin>>> {
        let Some(position) = self
            .head
            .transaction_locations(&outpoint.txid)
            .map_err(head_err)?
            .best_chain
        else {
            return Ok(None);
        };
        let block = self
            .head
            .best_block_by_height(position.block.height)
            .filter(|block| block.reference == position.block)
            .ok_or_else(|| {
                ChainViewError::Fatal(format!(
                    "the window locates {} in {:?}, which is not on its best chain",
                    outpoint.txid, position.block
                ))
            })?;
        let output = usize::try_from(position.tx_index)
            .ok()
            .and_then(|slot| block.block.transactions().get(slot))
            .filter(|tx| tx.txid == outpoint.txid)
            .ok_or_else(|| {
                ChainViewError::Fatal(format!(
                    "the window's block {:?} holds no {} at {}",
                    position.block, outpoint.txid, position.tx_index
                ))
            })?
            .transparent
            .coin(outpoint.index);
        Ok(Some(output))
    }
}

impl<Reader, HeadSnapshot, Source> TxOutSetRead for ComposerSnapshot<Reader, HeadSnapshot, Source>
where
    Reader: ChainStoreReader + TxOutSetIndex + SpentOutputIndex + TransactionIndex,
    HeadSnapshot: ChainHeadTxOutSetService,
    Source: ChainViewSource,
{
    /// The head's set at the tip: the store's set at its tip extended by the
    /// head's `txout_set` extension, so there is nothing to merge here.
    async fn txout_set(&self) -> Result<TxOutSetAccumulator> {
        if !self.served.contains(ChainCapability::TxOutSet) {
            return Err(withheld(ChainCapability::TxOutSet));
        }
        if !self.config.store_enabled {
            return Err(ChainViewError::NotBuilt(
                "the txout set starts from the finalised store, which is disabled",
            ));
        }
        if !self.coverage.contiguous() {
            return Err(self.store_gap("the txout set needs the store to reach the window"));
        }
        self.head.txout_set().map_err(head_err)
    }
}

impl<Reader, HeadSnapshot, Source> ComposerSnapshot<Reader, HeadSnapshot, Source>
where
    Source: ChainViewSource,
{
    /// The shape every transparent-address read shares.
    ///
    /// Each one refuses the same two ways before it asks anything — the
    /// deployment may withhold the capability, and the validator may be
    /// disabled. Only the port call differs, so it arrives as the future it
    /// returns and the rest is written once.
    ///
    /// An address never paid is an ordinary answer from these ports, so every
    /// domain error they raise is an invalid request.
    ///
    /// A caller builds that future before the guards run, which costs nothing:
    /// an `async fn` does no work until awaited, so a withheld capability still
    /// never reaches the validator.
    async fn address_query<T, E, N>(
        &self,
        call: impl core::future::Future<
            Output = core::result::Result<T, zaino_source::QueryError<E, N>>,
        >,
        range_of: fn(&E) -> Option<(Height, Height)>,
    ) -> Result<T>
    where
        E: core::fmt::Debug + core::fmt::Display,
        N: std::error::Error + Into<zaino_source::NonDomainError>,
    {
        if !self.served.contains(ChainCapability::AddressHistory) {
            return Err(withheld(ChainCapability::AddressHistory));
        }
        self.fetch
            .require("address history needs the validator, which is disabled")?;
        match call.await {
            Err(zaino_source::QueryError::Domain(error)) => match range_of(&error) {
                Some((start, end)) => Err(invalid_range(start, end)),
                None => fetch::answered(Err(zaino_source::QueryError::<_, N>::Domain(error))),
            },
            answer => fetch::answered(answer),
        }
    }
}

impl<Reader, HeadSnapshot, Source> AddressRead for ComposerSnapshot<Reader, HeadSnapshot, Source>
where
    Reader: ChainStoreReader + TransparentHistoryIndex,
    HeadSnapshot: ChainHeadTransparentHistoryService,
    Source: ChainViewSource,
{
    // The store's effects to its tip and the head's above it where both build
    // address history with nothing between them, shaped as the validator
    // shapes them; else the validator's answers.

    async fn address_balance(&self, addresses: &[CoinAddress]) -> Result<AddressBalance> {
        let Some(span) = self.local_span(addresses, None)? else {
            return self
                .address_query(
                    self.fetch.source().get_address_balance(encoded(addresses)),
                    |_| None,
                )
                .await;
        };
        // every spend is of an output received at or below it, so the whole
        // history's net is what is unspent
        let (received, spent) = self.flow(&span).await?;
        let balance = received
            .net(spent)
            .and_then(|net| u64::try_from(net.as_i64()).ok())
            .and_then(|net| Zatoshis::new(net).ok())
            .ok_or_else(|| amount_err("an address spent more than it received"))?;
        Ok(AddressBalance { balance, received })
    }

    async fn address_utxos(&self, addresses: &[CoinAddress], page: UtxoPage) -> Result<Vec<Utxo>> {
        let Some(span) = self.local_span(addresses, None)? else {
            return self
                .address_query(
                    self.fetch
                        .source()
                        .get_address_utxos(encoded(addresses), page),
                    |_| None,
                )
                .await;
        };
        let utxos = AddressEffects::ordered(self.unspent(&span, page.start()).await?)
            .all
            .into_iter()
            .filter_map(|effect| {
                Some(Utxo {
                    address: effect.address.clone(),
                    txid: effect.txid,
                    output_index: effect.index,
                    lock: effect.credit.clone()?,
                    satoshis: effect.value,
                    height: effect.height,
                })
            })
            .collect();
        page.select(utxos, |utxo| utxo.height).map_err(|limit| {
            ChainViewError::Rejected(format!(
                "more than {limit} unspent outputs match; page with startHeight and maxEntries"
            ))
        })
    }

    async fn address_txids(
        &self,
        addresses: &[CoinAddress],
        start: Height,
        end: Height,
    ) -> Result<Vec<TransactionId>> {
        let range = Some((start, end, RangeRule::Clamped));
        let Some(span) = self.local_span(addresses, range)? else {
            return self
                .address_query(
                    self.fetch
                        .source()
                        .get_address_txids(encoded(addresses), start, end),
                    |error| match error {
                        zaino_source::GetAddressTxidsError::InvalidRange { start, end } => {
                            Some((*start, *end))
                        }
                        _ => None,
                    },
                )
                .await;
        };
        // each transaction once, in chain order
        let limit = self.config.max_address_scan_rows;
        let mut touched: std::collections::BTreeMap<(Height, u32), TransactionId> =
            std::collections::BTreeMap::new();
        self.each_page(&span, |effects| {
            for effect in effects {
                touched.insert((effect.height, effect.position), effect.txid);
            }
            within(touched.len(), limit, "transactions")?;
            capped(touched.len())
        })
        .await?;
        Ok(touched.into_values().collect())
    }

    async fn address_deltas(
        &self,
        addresses: &[CoinAddress],
        start: Height,
        end: Height,
    ) -> Result<Vec<AddressDelta>> {
        let range = Some((start, end, RangeRule::Ordered));
        let Some(span) = self.local_span(addresses, range)? else {
            return self
                .address_query(
                    self.fetch
                        .source()
                        .get_address_deltas(encoded(addresses), start, end),
                    |error| match error {
                        zaino_source::GetAddressDeltasError::InvalidRange { start, end } => {
                            Some((*start, *end))
                        }
                        _ => None,
                    },
                )
                .await;
        };
        // the answer is the rows, so they are held, and bounded (K-01)
        let limit = self.config.max_address_scan_rows;
        let mut rows = Vec::new();
        self.each_page(&span, |effects| {
            rows.extend(effects);
            within(rows.len(), limit, "rows of address history")
        })
        .await?;
        let effects = AddressEffects::ordered(rows);
        capped(effects.transactions())?;
        effects
            .all
            .iter()
            .map(|effect| {
                let value = i64::try_from(u64::from(effect.value))
                    .map_err(|_| amount_err("a value past i64"))?;
                let signed = match effect.credit {
                    Some(_) => Some(value),
                    None => value.checked_neg(),
                }
                .ok_or_else(|| amount_err("a debit past i64"))?;
                Ok(AddressDelta {
                    satoshis: SignedZatoshis::try_new(signed)
                        .map_err(|error| amount_err(&error.to_string()))?,
                    txid: effect.txid,
                    index: effect.index,
                    height: effect.height,
                    address: effect.address.clone(),
                    block_index: Some(effect.position),
                })
            })
            .collect()
    }
}

/// One effect on a queried address: an output paying it (`credit`, with what
/// the output is locked to) or an input spending such an output.
struct AddressEffect {
    address: CoinAddress,
    height: Height,
    position: u32,
    txid: TransactionId,
    /// A credit's index in the outpoint space both kinds of output share; a
    /// debit's position in its own input list.
    index: u32,
    value: Zatoshis,
    /// The output's script or PQ lock for a credit; `None` for a debit.
    credit: Option<TransparentLock>,
    /// The outpoint created (credit) or spent (debit).
    outpoint: Outpoint,
}

/// The effects of one query, in the validator's order: by height, position
/// and index, a credit before a debit at the same index.
struct AddressEffects {
    all: Vec<AddressEffect>,
}

impl AddressEffects {
    fn ordered(mut all: Vec<AddressEffect>) -> Self {
        // at one index a credit leads a debit, and a legacy input a PQ input
        // (the two input lists are each numbered from zero)
        all.sort_by_key(|effect| {
            (
                effect.height,
                effect.position,
                effect.index,
                effect.credit.is_none(),
                matches!(effect.address, CoinAddress::Pq(_)),
            )
        });
        Self { all }
    }

    /// How many transactions touch the addresses.
    fn transactions(&self) -> usize {
        let txids = self.all.iter().map(|effect| effect.txid);
        txids.collect::<std::collections::HashSet<_>>().len()
    }
}

/// The history one query reads: each address once, by the key it is indexed
/// under, over heights the chain holds. Empty where `start` is above `end`.
struct AddressSpan {
    addresses: HashMap<CoinKey, CoinAddress>,
    start: Height,
    end: Height,
}

/// A share of all outpoints: those whose key starts with `prefix`, `bits` long.
#[derive(Clone, Copy, Default)]
struct OutpointShare {
    bits: u32,
    prefix: u32,
}

impl OutpointShare {
    fn holds(&self, outpoint: &Outpoint) -> bool {
        // a txid is uniform; the index parts one transaction's outputs
        let [a, b, c, d, ..] = <[u8; 32]>::from(outpoint.txid);
        let key =
            u32::from_le_bytes([a, b, c, d]).wrapping_add(outpoint.index.wrapping_mul(0x9e37_79b9));
        let unused = u32::BITS.saturating_sub(self.bits);
        key.checked_shr(unused).unwrap_or(0) == self.prefix
    }

    /// The share as two; `None` for one outpoint key.
    fn halves(self) -> Option<(Self, Self)> {
        let bits = self.bits.checked_add(1).filter(|bits| *bits <= u32::BITS)?;
        let prefix = self.prefix << 1;
        let half = |prefix| Self { bits, prefix };
        Some((half(prefix), half(prefix | 1)))
    }
}

/// Rows of history read at a time where each is joined with its transaction,
/// and where its value alone is read. A request that ends stops at the next.
const PAGE_ROWS: usize = 25_000;
const FLOW_PAGE_ROWS: usize = 500_000;

impl<Reader, HeadSnapshot, Source> ComposerSnapshot<Reader, HeadSnapshot, Source>
where
    Reader: ChainStoreReader + TransparentHistoryIndex,
    HeadSnapshot: ChainHeadTransparentHistoryService,
    Source: ChainViewSource,
{
    /// The history of `addresses` over `range` (`None`: the whole chain) where
    /// it is all held here. `None` sends the read to the validator: address
    /// history not built locally. A withheld capability and an address for
    /// another network are refused here, as the validator refuses them.
    fn local_span(
        &self,
        addresses: &[CoinAddress],
        range: Option<(Height, Height, RangeRule)>,
    ) -> Result<Option<AddressSpan>> {
        if !self.served.contains(ChainCapability::AddressHistory) {
            return Err(withheld(ChainCapability::AddressHistory));
        }
        let local = both_build(
            &self.config,
            self.reader.capabilities(),
            StoreCapability::TransparentHistory,
            self.head.capabilities(),
            HeadCapability::TransparentHistory,
        ) && self.coverage.contiguous();
        if !local {
            return Ok(None);
        }
        let tip = self.head.best_tip().height;
        let range = match range {
            Some((start, end, rule)) => {
                let (from, to) = match rule {
                    RangeRule::Ordered => (start, end),
                    RangeRule::Clamped => (
                        start.min(tip),
                        match end {
                            Height::GENESIS => tip,
                            end => end.min(tip),
                        },
                    ),
                };
                if from > to {
                    return Err(invalid_range(start, end));
                }
                Some((from, to))
            }
            None => None,
        };
        let network = self.reader.network();
        if let Some(foreign) = addresses.iter().find(|address| !address.is_for(network)) {
            return Err(ChainViewError::Rejected(format!(
                "an address for another network: {}",
                foreign.as_str()
            )));
        }
        let by_key: HashMap<CoinKey, CoinAddress> = addresses
            .iter()
            .map(|address| (address.key(), address.clone()))
            .collect();
        let (start, end) = range.unwrap_or((Height::GENESIS, tip));
        Ok(Some(AddressSpan {
            addresses: by_key,
            start,
            end: end.min(tip),
        }))
    }

    /// The part of `span` the store answers, to its tip.
    fn stored(&self, span: &AddressSpan) -> Option<(Height, Height)> {
        let end = span.end.min(self.coverage.store_top?);
        (span.start <= end).then_some((span.start, end))
    }

    /// The part of `span` the head answers, above the store's tip.
    fn recent(&self, span: &AddressSpan) -> Option<(Height, Height)> {
        let above = match self.coverage.store_top {
            Some(top) => top.checked_add(1)?,
            None => Height::GENESIS,
        };
        let start = span.start.max(above);
        (start <= span.end).then_some((start, span.end))
    }

    /// `most` rows a page, within the query bound.
    fn page_rows(&self, most: usize) -> usize {
        most.min(self.config.max_address_scan_rows)
    }

    /// A page of what the window did for `key`, read on the blocking pool.
    async fn head_page(
        &self,
        key: CoinKey,
        (start, end): (Height, Height),
    ) -> Result<(
        zaino_chain_head::transparent::ChainHeadAddressEffects,
        Option<Height>,
    )> {
        let head = self.head.clone();
        let rows = self.page_rows(PAGE_ROWS);
        tokio::task::spawn_blocking(move || head.address_page(key, start, end, rows))
            .await
            .map_err(|error| {
                ChainViewError::Fatal(format!("an address read did not finish: {error}"))
            })?
            .map_err(head_err)
    }

    /// What `span`'s addresses received and spent in all.
    async fn flow(&self, span: &AddressSpan) -> Result<(ZatoshisFlowSum, ZatoshisFlowSum)> {
        let overflowed = || amount_err("an address's flow overflowed");
        let sum = |values: &mut dyn Iterator<Item = Zatoshis>| {
            ZatoshisFlowSum::try_accumulate(values).ok_or_else(overflowed)
        };
        let join = |total: ZatoshisFlowSum, more| total.try_join(more).ok_or_else(overflowed);
        let mut received = ZatoshisFlowSum::from_summed(0);
        let mut spent = ZatoshisFlowSum::from_summed(0);
        for key in span.addresses.keys().copied() {
            let mut rest = self.stored(span);
            while let Some((start, end)) = rest {
                let page = self
                    .reader
                    .address_flow(key, start, end, self.page_rows(FLOW_PAGE_ROWS))
                    .await
                    .map_err(store_err)?;
                received = join(received, page.received)?;
                spent = join(spent, page.spent)?;
                rest = page.next.map(|next| (next, end));
            }
            let mut rest = self.recent(span);
            while let Some((start, end)) = rest {
                let (page, next) = self.head_page(key, (start, end)).await?;
                received = join(received, sum(&mut page.outputs.iter().map(|o| o.value))?)?;
                spent = join(spent, sum(&mut page.spends.iter().map(|s| s.value))?)?;
                rest = next.map(|next| (next, end));
            }
        }
        Ok((received, spent))
    }

    /// The credits of `span` at or above `from` that nothing in it spends.
    ///
    /// Coins spent later in the history are held until their spend is read.
    /// Where they pass the bound, half the outpoints are set down for a pass
    /// of their own, so a long history costs passes, not memory, and only
    /// what is unspent at the end is refused for being too much.
    async fn unspent(&self, span: &AddressSpan, from: Height) -> Result<Vec<AddressEffect>> {
        let limit = self.config.max_address_scan_rows;
        let mut unspent = Vec::new();
        let mut shares = vec![OutpointShare::default()];
        while let Some(mut share) = shares.pop() {
            let mut open: HashMap<Outpoint, AddressEffect> = HashMap::new();
            self.each_page(span, |effects| {
                for effect in effects {
                    match effect.credit {
                        Some(_) if effect.height < from || !share.holds(&effect.outpoint) => {}
                        Some(_) => {
                            open.insert(effect.outpoint, effect);
                        }
                        None => {
                            open.remove(&effect.outpoint);
                        }
                    }
                }
                while open.len() > limit {
                    let Some((kept, later)) = share.halves() else {
                        return within(open.len(), limit, "unspent outputs");
                    };
                    open.retain(|outpoint, _| kept.holds(outpoint));
                    shares.push(later);
                    share = kept;
                }
                Ok(())
            })
            .await?;
            unspent.extend(open.into_values());
            within(unspent.len(), limit, "unspent outputs")?;
        }
        Ok(unspent)
    }

    /// Gives `each` every effect in `span` a page at a time: one address after
    /// another, each in chain order, a page's credits before its debits.
    async fn each_page(
        &self,
        span: &AddressSpan,
        mut each: impl FnMut(Vec<AddressEffect>) -> Result<()> + Send,
    ) -> Result<()> {
        for (key, address) in &span.addresses {
            let mut rest = self.stored(span);
            while let Some((start, end)) = rest {
                let page = self
                    .reader
                    .address_page(*key, start, end, self.page_rows(PAGE_ROWS))
                    .await
                    .map_err(store_err)?;
                let credits = page.effects.outputs.into_iter().map(|o| AddressEffect {
                    address: address.clone(),
                    height: o.position.height,
                    position: o.position.tx_index,
                    txid: o.txid,
                    index: o.outpoint.index,
                    value: o.output.value(),
                    credit: Some(o.output.lock()),
                    outpoint: o.outpoint,
                });
                let debits = page.effects.spends.into_iter().map(|s| AddressEffect {
                    address: address.clone(),
                    height: s.position.height,
                    position: s.position.tx_index,
                    txid: s.txid,
                    index: s.input_index,
                    value: s.value,
                    credit: None,
                    outpoint: s.outpoint,
                });
                each(credits.chain(debits).collect())?;
                rest = page.next.map(|next| (next, end));
            }
            let mut rest = self.recent(span);
            while let Some((start, end)) = rest {
                let (page, next) = self.head_page(*key, (start, end)).await?;
                let credits = page.outputs.into_iter().map(|o| AddressEffect {
                    address: address.clone(),
                    height: o.block.height,
                    position: o.tx_index,
                    txid: o.outpoint.txid,
                    index: o.outpoint.index,
                    value: o.value,
                    credit: Some(o.lock),
                    outpoint: o.outpoint,
                });
                let debits = page.spends.into_iter().map(|s| AddressEffect {
                    address: address.clone(),
                    height: s.block.height,
                    position: s.tx_index,
                    txid: s.txid,
                    index: s.input_index,
                    value: s.value,
                    credit: None,
                    outpoint: s.outpoint,
                });
                each(credits.chain(debits).collect())?;
                rest = next.map(|next| (next, end));
            }
        }
        Ok(())
    }
}

// ***** The chain history tree *****

impl<Reader, HeadSnapshot, Source> HistoryTreeRead
    for ComposerSnapshot<Reader, HeadSnapshot, Source>
where
    Reader: ChainStoreReader + HistoryTreeIndex,
    HeadSnapshot: ChainHeadHistoryTreeService,
    Source: ChainViewSource,
{
    async fn history_root(&self, height: Height) -> Result<Option<[u8; 32]>> {
        match self.history_provider(height)? {
            None => Ok(None),
            Some(Provider::Store) => self.reader.history_root(height).await.map_err(store_err),
            Some(_) => self.head.history_root(height).map_err(head_err),
        }
    }

    async fn history_epoch(&self, height: Height) -> Result<Option<HistoryEpoch>> {
        match self.history_provider(height)? {
            None => Ok(None),
            Some(Provider::Store) => self.reader.history_epoch(height).await.map_err(store_err),
            Some(_) => Ok(self
                .head
                .history_epoch(height)
                .map_err(head_err)?
                .map(|epoch| HistoryEpoch {
                    branch: epoch.branch,
                    length: epoch.length,
                })),
        }
    }

    async fn history_entries(
        &self,
        height: Height,
        positions: &[u32],
    ) -> Result<Vec<Option<Vec<u8>>>> {
        let provider = match self.history_provider(height)? {
            None => return Ok(vec![None; positions.len()]),
            Some(provider) => provider,
        };
        if provider == Provider::Store {
            return self
                .reader
                .history_entries(height, positions)
                .await
                .map_err(store_err);
        }
        // the head holds what its window appended; positions below its seed
        // are the store's, in the same epoch (an MMR entry never changes)
        let mut entries = self
            .head
            .history_entries(height, positions)
            .map_err(head_err)?;
        let (Some(store_top), Some(epoch)) = (
            self.coverage.store_top,
            self.head.history_epoch(height).map_err(head_err)?,
        ) else {
            return Ok(entries);
        };
        let same_epoch = self
            .reader
            .history_epoch(store_top)
            .await
            .map_err(store_err)?
            .is_some_and(|stored| stored.branch == epoch.branch);
        if !same_epoch {
            return Ok(entries);
        }
        let missing: Vec<u32> = positions
            .iter()
            .zip(&entries)
            .filter(|(position, entry)| entry.is_none() && **position < epoch.length)
            .map(|(position, _)| *position)
            .collect();
        let stored = self
            .reader
            .history_entries(store_top, &missing)
            .await
            .map_err(store_err)?;
        let mut stored = missing.into_iter().zip(stored);
        for (position, entry) in positions.iter().zip(entries.iter_mut()) {
            if entry.is_none() && *position < epoch.length {
                if let Some((_, filled)) = stored.next() {
                    *entry = filled;
                }
            }
        }
        Ok(entries)
    }
}

impl<Reader, HeadSnapshot, Source> ComposerSnapshot<Reader, HeadSnapshot, Source>
where
    Reader: ChainStoreReader,
    HeadSnapshot: ChainHeadSnapshot,
{
    /// Who answers the history tree at `height`: the store at or below its
    /// tip, the head above it; `None` above the tip. Refused where the two
    /// do not both build it or something lies between them.
    fn history_provider(&self, height: Height) -> Result<Option<Provider>> {
        if !self.served.contains(ChainCapability::HistoryTree) {
            return Err(withheld(ChainCapability::HistoryTree));
        }
        let built = both_build(
            &self.config,
            self.reader.capabilities(),
            StoreCapability::HistoryTree,
            self.head.capabilities(),
            HeadCapability::HistoryTree,
        );
        if !built {
            return Err(ChainViewError::NotBuilt(
                "the history tree needs the store's and the chain head's",
            ));
        }
        if !self.coverage.contiguous() {
            return Err(self.store_gap("the history tree cannot span what the store has not built"));
        }
        if height > self.head.best_tip().height {
            return Ok(None);
        }
        Ok(Some(match self.coverage.store_top {
            Some(top) if height <= top => Provider::Store,
            _ => Provider::Head,
        }))
    }
}

/// The store's spender as a spend status.
fn stored_spender(spender: zaino_chain_store::SpenderRef) -> SpendStatus {
    SpendStatus::SpentBy {
        txid: spender.txid,
        input_index: spender.input_index,
        list: spender.list,
        height: spender.position.height,
    }
}

/// How the validator checks a queried range before answering.
#[derive(Clone, Copy)]
enum RangeRule {
    /// Refused when inverted.
    Ordered,
    /// zebrad's `build_height_range`: clamped to the tip, an end of 0 the
    /// tip, then refused when inverted.
    Clamped,
}

/// An answer over the validator's result limit is refused, as it refuses it.
fn capped(rows: usize) -> Result<()> {
    within(rows, zaino_source::MAX_ADDRESS_QUERY_RESULTS, "results")
}

/// Refuses a query that holds more than `limit` of `what`.
fn within(held: usize, limit: usize, what: &str) -> Result<()> {
    match held > limit {
        true => Err(ChainViewError::Rejected(format!(
            "more than {limit} {what}"
        ))),
        false => Ok(()),
    }
}

/// A range the validator refuses: inverted, or (for txids) past the tip.
fn invalid_range(start: Height, end: Height) -> ChainViewError {
    ChainViewError::InvalidRange { start, end }
}

/// Amounts that left their range: the store and head disagree with the chain.
fn amount_err(what: &str) -> ChainViewError {
    ChainViewError::Fatal(what.to_owned())
}

/// Addresses as the source ports name them.
///
/// The ports take encoded strings because that is what the validator's RPC
/// takes; this crate's surface takes the domain type, so the encoding happens
/// once here rather than at every call site.
fn encoded(addresses: &[CoinAddress]) -> Vec<String> {
    addresses
        .iter()
        .map(|address| address.as_str().to_owned())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Halving a share down to one key always leaves an outpoint in exactly
    /// one of the shares.
    #[test]
    fn an_outpoint_is_in_one_share_at_every_depth() {
        for seed in 0..64u8 {
            let outpoint = Outpoint {
                txid: TransactionId::from([seed.wrapping_mul(37); 32]),
                index: u32::from(seed),
            };
            let mut share = OutpointShare::default();
            assert!(share.holds(&outpoint), "the whole holds every outpoint");
            while let Some((left, right)) = share.halves() {
                assert_ne!(left.holds(&outpoint), right.holds(&outpoint));
                share = match left.holds(&outpoint) {
                    true => left,
                    false => right,
                };
            }
            assert_eq!(share.bits, u32::BITS);
        }
    }

    /// A capability the head does not build is not built; a failed extension
    /// or a built one that fails to read is a fault, never a reason to fall
    /// back.
    #[test]
    fn head_errors_keep_not_built_apart_from_faults() {
        assert!(matches!(
            head_err(ChainHeadError::NotBuilt {
                capability: "tree state"
            }),
            ChainViewError::NotBuilt(_)
        ));
        assert!(matches!(
            head_err(ChainHeadError::Failed {
                capability: "the txout set",
                reason: "fold".to_owned(),
            }),
            ChainViewError::Fatal(_)
        ));
        assert!(matches!(
            head_err(ChainHeadError::ReadFailed {
                capability: "transparent history",
                reason: "overlay".to_owned(),
            }),
            ChainViewError::Fatal(_)
        ));
    }

    /// The store moves 40 blocks and the head rebases onto it between the
    /// two reads of one snapshot: read head first, the reader's tip is still
    /// at or above the head's starting block, so the address answers lose
    /// nothing and equal the validator's.
    // multi_thread required: the hook blocks in place on the store's build
    #[tokio::test(flavor = "multi_thread")]
    async fn a_store_moving_between_the_reads_leaves_no_gap() {
        use crate::common::{chain, height, rig, TIP};
        use zaino_primitives::types::Network;

        let store_top = TIP - 50;
        let local = rig(chain())
            .store_to(store_top)
            .extended_head()
            .build()
            .await;
        let (store, head) = (local.store.clone(), Arc::clone(&local.head));
        let view = local.view().between_reads(move || {
            tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(async {
                    store
                        .build_to(height(store_top + 40))
                        .await
                        .expect("builds");
                    head.advance_once().await.expect("rebases");
                })
            })
        });
        let snapshot = view.snapshot();
        let reference = rig(chain()).store_to(store_top).build().await;
        let expected = reference.view().snapshot();
        let miner = vec![CoinAddress::Legacy(
            zaino_primitives::types::TransparentAddress::try_new(
                zaino_source_mock::address_of(&zaino_source_mock::MINER_SCRIPT, Network::Regtest)
                    .expect("standard"),
            )
            .expect("valid"),
        )];
        let (start, end) = (height(0), height(TIP));
        assert_eq!(
            snapshot
                .address_deltas(&miner, start, end)
                .await
                .expect("answered"),
            expected
                .address_deltas(&miner, start, end)
                .await
                .expect("answered")
        );
        assert_eq!(
            snapshot.address_balance(&miner).await.expect("answered"),
            expected.address_balance(&miner).await.expect("answered")
        );
    }
}
