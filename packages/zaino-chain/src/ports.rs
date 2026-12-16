//! What a chain view offers, split so a bound names what it uses.
//!
//! [`ChainViewSnapshot`] bundles the reads every composition can answer. A
//! consumer needing an optional one names it beside the bundle:
//!
//! ```ignore
//! fn serve(chain: impl ChainViewSnapshot + SpendRead) { .. }
//! ```
//!
//! # Ranges stream; points do not
//!
//! A range read returns a stream of *chunks*. Chunks rather than single blocks
//! because per-item overhead across hundreds of thousands of blocks dominates,
//! and streaming rather than a `Vec` because a wallet syncing the whole chain
//! would otherwise materialise it — with thousands of clients doing so at once,
//! that is the difference between bounded and unbounded memory.
//!
//! Every range runs from `start` to `end` inclusive, in either direction:
//! ascending when `start <= end`, descending when `start > end`. Either way it
//! is truncated at the chain tip, and a descending read costs no more memory
//! than an ascending one.
//!
//! The streams are lazy, so a slow client applies backpressure by not polling
//! rather than by filling a buffer. `use<Self>` excludes the `&self` lifetime,
//! making them `'static` so a consumer can move one into a spawned task; an
//! implementation clones what the walk needs, which is cheap here because a
//! snapshot is a handful of `Arc`s.

use core::future::Future;

use futures::Stream;
use tokio::sync::watch;
use zaino_chain_store::{HistoryEpoch, PoolFilter, TxOutSetAccumulator};
use zaino_primitives::types::{
    rpc::{ChainTip, TransactionVerbosity},
    AddressBalance, AddressDelta, BlockHash, BlockHeader, BlockRef, ChainStateEpoch, CoinAddress,
    CompactBlock, Height, Outpoint, ShieldedPool, SubtreeIndex, SubtreeRoot, TransactionId,
    TransparentCoin, Treestate, Utxo,
};
use zaino_source::{TransactionAnswer, UtxoPage};

use crate::block::ChainBlock;
use crate::capability::{ServiceabilityManifest, ServiceableRange};
use crate::error::Result;
use crate::types::{BlockId, ChainScope, Locator, SpendStatus, TransactionLocations};

/// A live chain view.
pub trait ChainView: Send + Sync {
    /// The pinned view its reads are answered from.
    type Snapshot: ChainViewSnapshot;

    /// Captures the current view.
    ///
    /// Neither fallible nor awaited: the chain head hands back a published
    /// snapshot infallibly, the watermark is an in-memory value updated on
    /// commit, and a store reader is cheap to clone. Every ingredient is
    /// present when the call is made, so there is nothing to await and no
    /// failure to invent — and with thousands of clients taking snapshots, this
    /// has to stay O(1).
    fn snapshot(&self) -> Self::Snapshot;

    /// Watches which chain state the view is on.
    ///
    /// A `watch` rather than a broadcast: a late subscriber wants the current
    /// state, not the history. The epoch changes on every tip change, reorgs
    /// included, so a consumer reacting to one takes a fresh snapshot and must
    /// not assume the new tip is a child of the old.
    fn subscribe_tip(&self) -> watch::Receiver<ChainStateEpoch>;

    /// What this view offers, and how far.
    fn serviceability(&self) -> ServiceabilityManifest;
}

/// An immutable view of the chain as of one tip.
///
/// Every read observes the chain as of the pinned tip and keeps doing so while
/// any clone lives — across reorgs and across the providers advancing
/// underneath.
pub trait ChainViewSnapshot:
    BlockRead
    + CompactBlockRead
    + TransactionRead
    + TreestateRead
    + ForkReconcile
    + Clone
    + Send
    + Sync
    + 'static
{
    /// The tip this view is pinned to.
    fn tip(&self) -> BlockRef;

    /// The chain state this view is pinned to.
    fn epoch(&self) -> ChainStateEpoch;

    /// The heights this view can answer between.
    fn serviceable_range(&self) -> ServiceableRange;
}

/// Blocks and headers.
pub trait BlockRead: Send + Sync {
    /// The canonical hash at `height`.
    fn block_hash(&self, height: Height) -> impl Future<Output = Result<Option<BlockHash>>> + Send;

    /// The height of `hash`, if it is on the canonical chain.
    ///
    /// `None` for a hash on a retained competing branch as well as one nobody
    /// holds: this answers about the best chain, and reporting a branch height
    /// would say "this block is at height N on the chain you are reading",
    /// which is false. [`ForkReconcile::fork_point`] is the branch question.
    fn block_height(&self, hash: BlockHash) -> impl Future<Output = Result<Option<Height>>> + Send;

    /// The indexed block at `at`.
    fn block(&self, at: BlockId) -> impl Future<Output = Result<Option<ChainBlock>>> + Send;

    /// The header of the block at `at`.
    fn block_header(&self, at: BlockId)
        -> impl Future<Output = Result<Option<BlockHeader>>> + Send;

    /// The headers from `start` to `end`, in either direction, as a stream of
    /// chunks: the store's from its headers index alone, the rest from the
    /// block each provider holds. Truncated at the chain tip.
    fn stream_headers(
        &self,
        start: Height,
        end: Height,
    ) -> impl Stream<Item = Result<Vec<BlockHeader>>> + Send + use<Self>;

    /// The consensus bytes of the block at `at`.
    ///
    /// Pinned to the snapshot: a height a local provider covers is fetched by
    /// the hash the snapshot holds there, so the answer is the block this view
    /// believes in even if the validator has since reorged. A pinned block the
    /// validator no longer serves is
    /// [`ChainViewError::Transient`](crate::ChainViewError::Transient).
    fn raw_block(&self, at: BlockId) -> impl Future<Output = Result<Option<Vec<u8>>>> + Send;

    /// The indexed blocks from `start` to `end`, in either direction, as a stream
    /// of chunks.
    ///
    /// May be answered by several providers at once — the store below its
    /// watermark, the validator across a range it has not built, the chain head
    /// above that — stitched in height order. Truncated at the chain tip, so a
    /// caller asks for what it wants and reads what it got.
    fn stream_blocks(
        &self,
        start: Height,
        end: Height,
    ) -> impl Stream<Item = Result<Vec<ChainBlock>>> + Send + use<Self>;

    /// The consensus bytes of the blocks from `start` to `end`, in either
    /// direction.
    ///
    /// Pinned to the snapshot exactly as [`Self::raw_block`] is.
    fn stream_raw_blocks(
        &self,
        start: Height,
        end: Height,
    ) -> impl Stream<Item = Result<Vec<Vec<u8>>>> + Send + use<Self>;
}

/// Compact blocks, for wallet sync.
///
/// Separate from [`BlockRead`] because the pool filter is part of the read: it
/// decides which of the store's per-pool data is decoded at all, so a
/// sapling-only wallet does not pay to decode orchard and ironwood on every
/// block of its sync.
pub trait CompactBlockRead: Send + Sync {
    /// The compact block at `height`.
    fn compact_block(
        &self,
        height: Height,
        pools: PoolFilter,
    ) -> impl Future<Output = Result<Option<CompactBlock>>> + Send;

    /// The compact blocks from `start` to `end`, in either direction, as a stream
    /// of chunks.
    ///
    /// The wallet-sync hot path, and the read this crate is shaped around.
    fn stream_compact(
        &self,
        start: Height,
        end: Height,
        pools: PoolFilter,
    ) -> impl Stream<Item = Result<Vec<CompactBlock>>> + Send + use<Self>;
}

/// Compact blocks as encoded `CompactBlock` messages, for serving: the same
/// blocks as [`CompactBlockRead`], each written once and shared by every
/// client through the view's frame cache. Under a nullifiers-only filter the
/// tree sizes are zero, as the protocol's nullifier responses carry.
#[cfg(feature = "frames")]
pub trait CompactFrameRead: Send + Sync {
    /// The encoded compact block at `height`.
    fn compact_frame(
        &self,
        height: Height,
        pools: PoolFilter,
    ) -> impl Future<Output = Result<Option<bytes::Bytes>>> + Send;

    /// The encoded compact blocks from `start` to `end`, in either direction,
    /// as a stream of chunks sized by their exact bytes.
    fn stream_compact_frames(
        &self,
        start: Height,
        end: Height,
        pools: PoolFilter,
    ) -> impl Stream<Item = Result<Vec<bytes::Bytes>>> + Send + use<Self>;
}

/// Transactions, and where they were mined.
pub trait TransactionRead: Send + Sync {
    /// The validator's `getrawtransaction` answer for `txid` at `verbosity`,
    /// where this view places the transaction: in a block the chain head or
    /// the store holds, or mined by the validator in a hole between them.
    /// `None` for a transaction it places nowhere, the validator's mempool
    /// included.
    fn raw_transaction(
        &self,
        txid: TransactionId,
        verbosity: TransactionVerbosity,
    ) -> impl Future<Output = Result<Option<TransactionAnswer>>> + Send;

    /// Everywhere this view knows `txid` to have been mined.
    ///
    /// A transaction sitting only in the mempool appears nowhere here: a chain
    /// view does not track a mempool, so a consumer distinguishing "unmined"
    /// from "unknown" asks the mempool separately.
    fn transaction_locations(
        &self,
        txid: TransactionId,
    ) -> impl Future<Output = Result<TransactionLocations>> + Send;
}

/// Commitment tree state.
pub trait TreestateRead: Send + Sync {
    /// The commitment trees as of the block at `at`, each with its root.
    fn treestate(&self, at: BlockId) -> impl Future<Output = Result<Option<Treestate>>> + Send;

    /// Subtree roots for `pool`, from `start_index`, at most `limit`.
    ///
    /// Indexed by subtree completion rather than by height, and the two do not
    /// correspond — a subtree completes when it fills, not on a block boundary.
    /// An inactive pool is [`Rejected`](crate::ChainViewError::Rejected).
    fn subtree_roots(
        &self,
        pool: ShieldedPool,
        start_index: SubtreeIndex,
        limit: Option<u16>,
    ) -> impl Future<Output = Result<Vec<SubtreeRoot>>> + Send;
}

/// The shape of the chain, and reconciling a client's view of it.
pub trait ForkReconcile: Send + Sync {
    /// Every tip of the retained graph, canonical and competing.
    fn chain_tips(&self) -> Vec<ChainTip>;

    /// The newest canonical block common to `locator` and this chain.
    fn fork_point(
        &self,
        locator: &Locator,
    ) -> impl Future<Output = Result<Option<BlockRef>>> + Send;

    /// The blocks from `from` up to the pinned tip, ascending.
    ///
    /// The companion to [`Self::fork_point`]: having found where a client
    /// diverged, this is what brings it forward.
    fn stream_blocks_to_tip(
        &self,
        from: Height,
    ) -> impl Stream<Item = Result<Vec<ChainBlock>>> + Send + use<Self>;
}

// ***** Optional capabilities *****
//
// Implemented only where the providers can supply them. A composition whose
// store lacks the backing index does not get these impls at all.

/// Transparent address history, of legacy addresses and PQ lookup addresses
/// alike.
///
/// An address never paid is an empty answer; an invalid request is
/// [`Rejected`](crate::ChainViewError::Rejected).
pub trait AddressRead: Send + Sync {
    /// The total transparent balance of these addresses.
    fn address_balance(
        &self,
        addresses: &[CoinAddress],
    ) -> impl Future<Output = Result<AddressBalance>> + Send;

    /// The `page` of these addresses' unspent transparent outputs, in chain
    /// order.
    fn address_utxos(
        &self,
        addresses: &[CoinAddress],
        page: UtxoPage,
    ) -> impl Future<Output = Result<Vec<Utxo>>> + Send;

    /// The transactions touching these addresses within `start..=end`.
    fn address_txids(
        &self,
        addresses: &[CoinAddress],
        start: Height,
        end: Height,
    ) -> impl Future<Output = Result<Vec<TransactionId>>> + Send;

    /// The balance changes of these addresses within `start..=end`.
    fn address_deltas(
        &self,
        addresses: &[CoinAddress],
        start: Height,
        end: Height,
    ) -> impl Future<Output = Result<Vec<AddressDelta>>> + Send;
}

/// What became of transparent outputs.
pub trait SpendRead: Send + Sync {
    /// What became of each outpoint, in the order asked.
    ///
    /// `scope` chooses how far to look: [`ChainScope::Finalised`] answers only
    /// from the store and is reorg-stable; [`ChainScope::FullChain`] includes
    /// the recent window, and refuses if the providers leave a range the
    /// validator cannot fill — it runs no spend index, so an answer spanning
    /// one would be silently incomplete.
    fn outpoint_spenders(
        &self,
        outpoints: &[Outpoint],
        scope: ChainScope,
    ) -> impl Future<Output = Result<Vec<SpendStatus>>> + Send;
}

/// The outputs transparent inputs spend.
pub trait PrevoutRead: Send + Sync {
    /// The coin each outpoint names on the snapshot's best chain, legacy or
    /// PQ, in the order asked. `None` where no best-chain transaction
    /// creates it.
    ///
    /// Local only: the store below the seam, the window above it. A hole
    /// between them is refused, as the validator runs no such index.
    fn previous_outputs(
        &self,
        outpoints: &[Outpoint],
    ) -> impl Future<Output = Result<Vec<Option<TransparentCoin>>>> + Send;
}

/// The unspent transparent output set's running totals.
pub trait TxOutSetRead: Send + Sync {
    /// The accumulator at the snapshot's tip, over the whole chain.
    ///
    /// The answer `gettxoutsetinfo` serves: the chain head's set, which starts
    /// from the store's accumulator at the store's tip and folds the window
    /// above it. Refused while the head has not built it: the validator keeps
    /// no such set.
    fn txout_set(&self) -> impl Future<Output = Result<TxOutSetAccumulator>> + Send;
}

/// The ZIP 221 chain history tree (C6): the store's to its tip, the chain
/// head's above it. No validator answers it, so it is refused where the two
/// do not cover the chain together.
pub trait HistoryTreeRead: Send + Sync {
    /// The `hashChainHistoryRoot` committed by the block after `height`;
    /// `None` before Heartwood or above the tip.
    fn history_root(&self, height: Height)
        -> impl Future<Output = Result<Option<[u8; 32]>>> + Send;

    /// The epoch (one per network upgrade) the tree is in after `height`.
    fn history_epoch(
        &self,
        height: Height,
    ) -> impl Future<Output = Result<Option<HistoryEpoch>>> + Send;

    /// The encoded MMR entries at `positions` of that epoch, in the order
    /// asked; `None` for a position the epoch does not hold.
    fn history_entries(
        &self,
        height: Height,
        positions: &[u32],
    ) -> impl Future<Output = Result<Vec<Option<Vec<u8>>>>> + Send;
}
