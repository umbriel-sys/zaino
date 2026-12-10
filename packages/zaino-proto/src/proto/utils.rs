use std::collections::BTreeSet;

use crate::proto::{
    compact_formats::{CompactBlock, CompactTx},
    service::{BlockId, BlockRange, PoolType},
};

/// Every pool a request may name — the `PoolType` variants minus `Invalid`.
const KNOWN_POOLS: [PoolType; 5] = [
    PoolType::Transparent,
    PoolType::Sapling,
    PoolType::Orchard,
    PoolType::Ironwood,
    PoolType::PqTransparent,
];

#[derive(Debug, PartialEq, Eq)]
/// Errors that can arise when mapping `PoolType` from an `i32` value.
pub enum PoolTypeError {
    /// Pool Type value was map to the enum `PoolType::Invalid`.
    InvalidPoolType,
    /// Pool Type value was mapped to value that can't be mapped to a known pool type.
    UnknownPoolType(i32),
    /// The same pool type was named more than once in one request.
    DuplicatePoolType,
}

/// Converts a vector of pool_types (i32) into its rich-type representation
/// Returns `PoolTypeError::InvalidPoolType` when invalid `pool_types` are found
/// or `PoolTypeError::UnknownPoolType` if unknown ones are found.
///
/// An empty vector means the client did not filter, so every shielded pool is
/// served — including Ironwood, which clients that predate the field simply
/// ignore as an unknown protobuf field. Backfilling only the pre-NU6.3 pools
/// here would serve blocks whose `chainMetadata.ironwoodCommitmentTreeSize`
/// counts commitments from actions the block omits; a scanning wallet sees
/// that as a tree-size discontinuity and treats it as a chain reorg.
///
/// The unfiltered pool set has exactly one definition:
/// [`PoolTypeFilter::default`]. This wire-decode path delegates to it so the
/// two cannot drift again (they had: the filter default gained Ironwood while
/// this backfill still listed only Sapling and Orchard).
pub fn pool_types_from_vector(pool_types: &[i32]) -> Result<Vec<PoolType>, PoolTypeError> {
    if pool_types.is_empty() {
        return Ok(PoolTypeFilter::default().to_pool_types_vector());
    }
    pool_types
        .iter()
        .map(|&raw| match PoolType::try_from(raw) {
            Ok(PoolType::Invalid) => Err(PoolTypeError::InvalidPoolType),
            Ok(pool_type) => Ok(pool_type),
            Err(_) => Err(PoolTypeError::UnknownPoolType(raw)),
        })
        .collect()
}

/// Converts a slice of `PoolType`s into the `Vec<i32>` wire representation.
pub fn pool_types_into_i32_vec(pool_types: &[PoolType]) -> Vec<i32> {
    pool_types.iter().map(|&p| p as i32).collect()
}

/// Errors that can be present in the request of the GetBlockRange RPC
pub enum GetBlockRangeError {
    /// Error: No start height given.
    NoStartHeightProvided,
    /// Error: No end height given.
    NoEndHeightProvided,
    /// Start height out of range. Failed to convert to u32.
    StartHeightOutOfRange,

    /// End height out of range. Failed to convert to u32.
    EndHeightOutOfRange,
    /// An invalid pool type request was provided.
    PoolTypeArgumentError(PoolTypeError),
}

/// `BlockRange` request that has been validated in terms of the semantics
/// of `GetBlockRange` RPC.
///
/// # Guarantees
///
/// - `start` and `end` were provided in the request and are held as the
///   `u32`s they parsed to, so the range guarantee is a type fact rather
///   than a documented promise.
/// - the requested pools have been validated into a [`PoolTypeFilter`].
pub struct ValidatedBlockRangeRequest {
    start: u32,
    end: u32,
    filter: PoolTypeFilter,
}

impl ValidatedBlockRangeRequest {
    /// Validates a `BlockRange` in terms of the `GetBlockRange` RPC.
    ///
    /// # Errors
    ///
    /// Returns:
    /// - [`GetBlockRangeError::NoStartHeightProvided`] if `request.start` is `None`.
    /// - [`GetBlockRangeError::NoEndHeightProvided`] if `request.end` is `None`.
    /// - [`GetBlockRangeError::StartHeightOutOfRange`] if `start` does not fit in a `u32`.
    /// - [`GetBlockRangeError::EndHeightOutOfRange`] if `end` does not fit in a `u32`.
    /// - [`GetBlockRangeError::PoolTypeArgumentError`] if pool types are invalid.
    pub fn new_from_block_range(
        request: &BlockRange,
    ) -> Result<ValidatedBlockRangeRequest, GetBlockRangeError> {
        // Presence is checked for both endpoints before either range check so
        // a request failing both reports the same error it always has.
        let start = provided_height(&request.start, GetBlockRangeError::NoStartHeightProvided)?;
        let end = provided_height(&request.end, GetBlockRangeError::NoEndHeightProvided)?;

        let start = u32::try_from(start).map_err(|_| GetBlockRangeError::StartHeightOutOfRange)?;
        let end = u32::try_from(end).map_err(|_| GetBlockRangeError::EndHeightOutOfRange)?;

        let filter = PoolTypeFilter::new_from_slice(&request.pool_types)
            .map_err(GetBlockRangeError::PoolTypeArgumentError)?;

        Ok(ValidatedBlockRangeRequest { start, end, filter })
    }

    /// Start Height of the BlockRange Request
    pub fn start(&self) -> u32 {
        self.start
    }

    /// End Height of the BlockRange Request
    pub fn end(&self) -> u32 {
        self.end
    }

    /// The validated pool filter of the BlockRange request
    pub fn pool_type_filter(&self) -> &PoolTypeFilter {
        &self.filter
    }
}

/// The height of a range endpoint, or `missing` when the endpoint was not
/// provided in the request.
fn provided_height(
    endpoint: &Option<BlockId>,
    missing: GetBlockRangeError,
) -> Result<u64, GetBlockRangeError> {
    endpoint
        .as_ref()
        .map(|block_id| block_id.height)
        .ok_or(missing)
}

/// The set of pools a request asks to be served.
///
/// Internally a set keyed by [`PoolType`], so "which pools exist" is
/// recorded once, in the enum (plus `KNOWN_POOLS`) — not once per method.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PoolTypeFilter {
    included: BTreeSet<PoolType>,
}

impl std::default::Default for PoolTypeFilter {
    /// The unfiltered pool set: every shielded pool, with neither
    /// transparent nor PQ transparent data.
    fn default() -> Self {
        Self::containing(|pool| !matches!(pool, PoolType::Transparent | PoolType::PqTransparent))
    }
}

impl PoolTypeFilter {
    /// A PoolType Filter that will include all existing pool types.
    pub fn includes_all() -> Self {
        Self::containing(|_| true)
    }

    /// The filter holding every known pool that satisfies `include`.
    fn containing(include: impl Fn(PoolType) -> bool) -> Self {
        PoolTypeFilter {
            included: KNOWN_POOLS.into_iter().filter(|&p| include(p)).collect(),
        }
    }

    /// create a `PoolTypeFilter` from a vector of raw i32 `PoolType`s
    /// If the vector is empty it will return `Self::default()`.
    /// If the vector contains `PoolType::Invalid` returns
    /// `PoolTypeError::InvalidPoolType`; if it names any pool more than
    /// once, returns `PoolTypeError::DuplicatePoolType`.
    pub fn new_from_slice(pool_types: &[i32]) -> Result<Self, PoolTypeError> {
        let pool_types = pool_types_from_vector(pool_types)?;

        Self::new_from_pool_types(&pool_types)
    }

    /// create a `PoolTypeFilter` from a slice of `PoolType`
    /// If the slice is empty it will return `Self::default()`.
    /// If the slice contains `PoolType::Invalid`, returns
    /// `PoolTypeError::InvalidPoolType`; if it names any pool more than
    /// once, returns `PoolTypeError::DuplicatePoolType`. A valid request
    /// therefore names at most the five known pools, each exactly once.
    pub fn new_from_pool_types(pool_types: &[PoolType]) -> Result<PoolTypeFilter, PoolTypeError> {
        if pool_types.is_empty() {
            return Ok(Self::default());
        }

        let included = pool_types
            .iter()
            .map(|&pool_type| match pool_type {
                PoolType::Invalid => Err(PoolTypeError::InvalidPoolType),
                pool_type => Ok(pool_type),
            })
            .collect::<Result<BTreeSet<_>, _>>()?;
        if included.len() != pool_types.len() {
            return Err(PoolTypeError::DuplicatePoolType);
        }
        Ok(PoolTypeFilter { included })
    }

    /// returns whether the filter includes transparent data
    pub fn includes_transparent(&self) -> bool {
        self.included.contains(&PoolType::Transparent)
    }

    /// returns whether the filter includes sapling data
    pub fn includes_sapling(&self) -> bool {
        self.included.contains(&PoolType::Sapling)
    }

    /// returns whether the filter includes orchard data
    pub fn includes_orchard(&self) -> bool {
        self.included.contains(&PoolType::Orchard)
    }

    /// returns whether the filter includes ironwood data
    pub fn includes_ironwood(&self) -> bool {
        self.included.contains(&PoolType::Ironwood)
    }

    /// returns whether the filter includes PQ transparent data (`pqVin`,
    /// `pqVout`), which `TRANSPARENT` does not select
    pub fn includes_pq_transparent(&self) -> bool {
        self.included.contains(&PoolType::PqTransparent)
    }

    /// Convert this filter into the corresponding `Vec<PoolType>`.
    ///
    /// The resulting vector contains each included pool type at most once,
    /// in `PoolType` declaration order.
    pub fn to_pool_types_vector(&self) -> Vec<PoolType> {
        self.included.iter().copied().collect()
    }

    /// testing only
    #[cfg(test)]
    fn from_checked_parts(
        include_transparent: bool,
        include_sapling: bool,
        include_orchard: bool,
        include_ironwood: bool,
    ) -> Self {
        // never PQ transparent: no caller asks for it
        let flags = [
            include_transparent,
            include_sapling,
            include_orchard,
            include_ironwood,
            false,
        ];
        PoolTypeFilter {
            included: KNOWN_POOLS
                .into_iter()
                .zip(flags)
                .filter_map(|(pool, included)| included.then_some(pool))
                .collect(),
        }
    }
}

impl CompactTx {
    /// Whether any per-pool field of this transaction is non-empty.
    pub fn has_pool_data(&self) -> bool {
        !self.vin.is_empty()
            || !self.vout.is_empty()
            || !self.spends.is_empty()
            || !self.outputs.is_empty()
            || !self.actions.is_empty()
            || !self.ironwood_actions.is_empty()
            || !self.pq_vin.is_empty()
            || !self.pq_vout.is_empty()
    }
}

/// Prunes a compact block of transaction information related to pools the
/// filter excludes, then omits transactions left with no pool data at all.
///
/// An unfiltered request is expressed as [`PoolTypeFilter::default`]; the
/// request-decode path ([`PoolTypeFilter::new_from_slice`]) produces it for
/// an empty `poolTypes` field.
pub fn prune_compact_block(mut block: CompactBlock, filter: &PoolTypeFilter) -> CompactBlock {
    block.vtx = block
        .vtx
        .into_iter()
        .map(|compact_tx| prune_compact_tx(compact_tx, filter))
        .filter(CompactTx::has_pool_data)
        .collect();
    block
}

/// Rebuilds one transaction keeping only the data of pools the filter
/// includes.
fn prune_compact_tx(compact_tx: CompactTx, filter: &PoolTypeFilter) -> CompactTx {
    let CompactTx {
        index,
        txid,
        fee,
        spends,
        outputs,
        actions,
        ironwood_actions,
        vin,
        vout,
        pq_vin,
        pq_vout,
    } = compact_tx;
    CompactTx {
        index,
        txid,
        fee,
        spends: included_or_empty(filter.includes_sapling(), spends),
        outputs: included_or_empty(filter.includes_sapling(), outputs),
        actions: included_or_empty(filter.includes_orchard(), actions),
        ironwood_actions: included_or_empty(filter.includes_ironwood(), ironwood_actions),
        vin: included_or_empty(filter.includes_transparent(), vin),
        vout: included_or_empty(filter.includes_transparent(), vout),
        pq_vin: included_or_empty(filter.includes_pq_transparent(), pq_vin),
        pq_vout: included_or_empty(filter.includes_pq_transparent(), pq_vout),
    }
}

/// `items` when `included`, the empty vector otherwise.
fn included_or_empty<T>(included: bool, items: Vec<T>) -> Vec<T> {
    if included {
        items
    } else {
        Vec::new()
    }
}

#[cfg(test)]
mod test {
    use crate::proto::{
        compact_formats::{CompactBlock, CompactTx},
        service::PoolType,
        utils::{prune_compact_block, PoolTypeError, PoolTypeFilter, KNOWN_POOLS},
    };

    #[test]
    fn test_pool_type_filter_fails_when_invalid() {
        let pools = [
            PoolType::Transparent,
            PoolType::Sapling,
            PoolType::Orchard,
            PoolType::Invalid,
        ]
        .to_vec();

        assert_eq!(
            PoolTypeFilter::new_from_pool_types(&pools),
            Err(PoolTypeError::InvalidPoolType)
        );
    }

    #[test]
    fn test_pool_type_filter_fails_when_duplicated() {
        let pools = [
            PoolType::Transparent,
            PoolType::Sapling,
            PoolType::Orchard,
            PoolType::Ironwood,
            PoolType::Orchard,
        ]
        .to_vec();

        assert_eq!(
            PoolTypeFilter::new_from_pool_types(&pools),
            Err(PoolTypeError::DuplicatePoolType)
        );
    }

    #[test]
    fn test_pool_type_filter_fails_on_minimal_duplicate() {
        assert_eq!(
            PoolTypeFilter::new_from_pool_types(&[PoolType::Orchard, PoolType::Orchard]),
            Err(PoolTypeError::DuplicatePoolType)
        );
    }

    #[test]
    fn test_pool_type_filter_t_z_o() {
        let pools = [
            PoolType::Transparent,
            PoolType::Sapling,
            PoolType::Orchard,
            PoolType::Ironwood,
        ]
        .to_vec();

        assert_eq!(
            PoolTypeFilter::new_from_pool_types(&pools),
            Ok(PoolTypeFilter::from_checked_parts(true, true, true, true))
        );
    }

    #[test]
    fn test_pool_type_filter_t() {
        let pools = [PoolType::Transparent].to_vec();

        assert_eq!(
            PoolTypeFilter::new_from_pool_types(&pools),
            Ok(PoolTypeFilter::from_checked_parts(
                true, false, false, false
            ))
        );
    }

    #[test]
    fn test_pool_type_filter_default() {
        assert_eq!(
            PoolTypeFilter::new_from_pool_types(&[]),
            Ok(PoolTypeFilter::default())
        );
    }

    /// Every pool is the four classic ones and PQ transparent, which only
    /// naming it selects.
    #[test]
    fn test_pool_type_filter_includes_all() {
        let all = PoolTypeFilter::includes_all();
        assert!(all.includes_pq_transparent());
        assert_eq!(PoolTypeFilter::new_from_pool_types(&KNOWN_POOLS), Ok(all));
        let classic = PoolTypeFilter::from_checked_parts(true, true, true, true);
        assert!(!classic.includes_pq_transparent());
        assert!(!PoolTypeFilter::default().includes_pq_transparent());
        assert_eq!(
            PoolTypeFilter::new_from_slice(&[5]).map(|filter| filter.to_pool_types_vector()),
            Ok(vec![PoolType::PqTransparent])
        );
    }

    /// PQ lists are kept only when the filter names PQ transparent, and a
    /// transaction with nothing else survives only then.
    #[test]
    fn pruning_keeps_pq_lists_only_when_named() {
        use crate::proto::compact_formats::{CompactPqTxOut, CompactTxIn};
        let tx = CompactTx {
            pq_vin: vec![CompactTxIn::default()],
            pq_vout: vec![CompactPqTxOut::default()],
            ..CompactTx::default()
        };
        let block = |filter: &PoolTypeFilter| {
            let block = CompactBlock {
                vtx: vec![tx.clone()],
                ..CompactBlock::default()
            };
            prune_compact_block(block, filter).vtx
        };
        assert!(block(&PoolTypeFilter::default()).is_empty());
        assert!(block(&PoolTypeFilter::from_checked_parts(true, true, true, true)).is_empty());
        let named = PoolTypeFilter::new_from_slice(&[5]).expect("a known pool");
        assert_eq!(block(&named), std::slice::from_ref(&tx));
    }

    /// Regression: an unfiltered request (empty `poolTypes`, what every
    /// pre-Ironwood client sends) must be served Ironwood actions. When the
    /// empty-vector backfill listed only the pre-NU6.3 shielded pools, the
    /// served compact blocks stripped `ironwoodActions` while
    /// `chainMetadata.ironwoodCommitmentTreeSize` still counted them, and
    /// scanning wallets reported a tree-size discontinuity (a phantom chain
    /// reorg) at the first block with an Ironwood coinbase.
    #[test]
    fn empty_pool_types_request_includes_ironwood() {
        let pools = crate::proto::utils::pool_types_from_vector(&[]).unwrap();
        assert!(pools.contains(&PoolType::Ironwood), "{pools:?}");

        let filter = PoolTypeFilter::new_from_slice(&[]).unwrap();
        assert!(filter.includes_ironwood());
        assert!(filter.includes_sapling());
        assert!(filter.includes_orchard());
        assert!(!filter.includes_transparent());
    }

    /// `prune_compact_block` clears the pools the filter leaves out and drops
    /// a transaction left with nothing, keeping the others' indexes.
    #[test]
    fn pruning_clears_excluded_pools_and_drops_empty_transactions() {
        use crate::proto::compact_formats::{CompactBlock, CompactSaplingSpend, CompactTx, TxOut};
        let spend = CompactSaplingSpend { nf: vec![1; 32] };
        let out = TxOut {
            value: 5,
            script_pub_key: vec![0x6a],
        };
        let block = CompactBlock {
            vtx: vec![
                CompactTx {
                    index: 0,
                    vout: vec![out.clone()],
                    ..Default::default()
                },
                CompactTx {
                    index: 1,
                    spends: vec![spend.clone()],
                    vout: vec![out.clone()],
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        let shielded = super::prune_compact_block(block.clone(), &PoolTypeFilter::default());
        assert_eq!(
            shielded.vtx,
            vec![CompactTx {
                index: 1,
                spends: vec![spend],
                ..Default::default()
            }]
        );
        let all = super::prune_compact_block(block.clone(), &PoolTypeFilter::includes_all());
        assert_eq!(all, block);
    }
}
