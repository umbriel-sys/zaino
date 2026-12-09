//! Which pools a compact-block read includes.

use super::ShieldedPool;

/// Which pools a block read should include, and whether shielded outputs are
/// read or only the nullifiers.
///
/// Pushed into the read rather than applied to the result. The store keeps
/// each pool's per-transaction data in its own columns, so a filter lets it
/// skip reading and decoding what the caller will not look at — which on a
/// range query is the difference between touching one pool's data and
/// touching all of them. Filtering afterwards would do the work anyway and
/// then discard it.
///
/// The default is every shielded pool with its outputs and no transparent
/// data, matching what a light wallet asks for. [`nullifiers_only`] keeps the
/// pools but drops their outputs: Sapling spends and each action's nullifier,
/// what `GetBlockNullifiers` serves.
///
/// # A pool set, not one flag per pool
///
/// The shielded pools are held as a set and transparent as a single flag,
/// because they are not four peers: transparent is a different kind of data,
/// and the shielded three are members of a list that grows — Ironwood is the
/// most recent, and will not be the last. With one field per pool, `all`,
/// `none`, `Default`, `with_pool` and `includes` each enumerated every variant,
/// so adding a pool meant finding and editing all five. The count is now
/// structural: a new pool is one entry in [`ShieldedPool::ALL`] and nothing
/// here changes.
///
/// [`nullifiers_only`]: Self::nullifiers_only
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PoolFilter {
    /// One bit per [`ShieldedPool`], indexed by its discriminant.
    shielded: u8,
    transparent: bool,
    /// PQ transparent inputs and outputs: selected apart from `transparent`,
    /// which does not include them.
    pq_transparent: bool,
    /// Whether shielded outputs are read, or only nullifiers.
    outputs: bool,
}

/// `pool`'s bit in [`PoolFilter::shielded`].
///
/// Taken from the discriminant rather than a match, so a pool added to the enum
/// is filterable without touching this.
fn bit(pool: ShieldedPool) -> u8 {
    1 << (pool as u8)
}

/// Every shielded pool's bit.
fn all_shielded() -> u8 {
    ShieldedPool::ALL
        .into_iter()
        .fold(0, |bits, pool| bits | bit(pool))
}

impl Default for PoolFilter {
    fn default() -> Self {
        Self {
            shielded: all_shielded(),
            transparent: false,
            pq_transparent: false,
            outputs: true,
        }
    }
}

impl PoolFilter {
    /// Every pool, transparent and PQ transparent included.
    pub fn all() -> Self {
        Self {
            shielded: all_shielded(),
            transparent: true,
            pq_transparent: true,
            outputs: true,
        }
    }

    /// No pool at all — header and txids only.
    pub fn none() -> Self {
        Self {
            shielded: 0,
            transparent: false,
            pq_transparent: false,
            outputs: true,
        }
    }

    /// The same filter, with transparent data included.
    pub fn with_transparent(mut self) -> Self {
        self.transparent = true;
        self
    }

    /// The same filter, with PQ transparent data included.
    pub fn with_pq_transparent(mut self) -> Self {
        self.pq_transparent = true;
        self
    }

    /// The same filter, with `pool` included.
    pub fn with_pool(mut self, pool: ShieldedPool) -> Self {
        self.shielded |= bit(pool);
        self
    }

    /// The same filter, reading only the included pools' nullifiers: Sapling
    /// spends and each action's nullifier, no outputs.
    pub fn nullifiers_only(mut self) -> Self {
        self.outputs = false;
        self
    }

    /// Whether transparent data is included.
    pub fn includes_transparent(&self) -> bool {
        self.transparent
    }

    /// Whether PQ transparent data is included.
    pub fn includes_pq_transparent(&self) -> bool {
        self.pq_transparent
    }

    /// Whether `pool` is included.
    pub fn includes(&self, pool: ShieldedPool) -> bool {
        self.shielded & bit(pool) != 0
    }

    /// Whether the included pools' outputs are read, not only nullifiers.
    pub fn includes_outputs(&self) -> bool {
        self.outputs
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The default is what a light wallet asks for: shielded pools with their
    /// outputs, no transparent data. Pinned because flipping it would silently
    /// change what every unfiltered range read costs.
    #[test]
    fn the_default_filter_is_shielded_only() {
        let filter = PoolFilter::default();
        assert!(!filter.includes_transparent());
        assert!(filter.includes(ShieldedPool::Sapling));
        assert!(filter.includes(ShieldedPool::Orchard));
        assert!(filter.includes(ShieldedPool::Ironwood));
        assert!(filter.includes_outputs());
    }

    #[test]
    fn none_includes_nothing_and_all_includes_everything() {
        let none = PoolFilter::none();
        assert!(!none.includes_transparent());
        assert!(!none.includes(ShieldedPool::Sapling));

        let all = PoolFilter::all();
        assert!(all.includes_transparent());
        assert!(all.includes(ShieldedPool::Ironwood));
        assert!(all.includes_outputs());
    }

    /// `all` and `none` answer for every pool there is, not for three of them.
    ///
    /// Iterates `ShieldedPool::ALL` rather than naming the variants, so a pool
    /// added to the enum is covered here without this test being updated —
    /// which is the property the representation is for. Naming them would
    /// reintroduce exactly the enumeration the fields used to have.
    #[test]
    fn every_pool_is_covered_by_all_and_by_none() {
        for pool in ShieldedPool::ALL {
            assert!(
                PoolFilter::all().includes(pool),
                "{pool} missing from the full filter"
            );
            assert!(
                !PoolFilter::none().includes(pool),
                "{pool} present in the empty filter"
            );
            assert!(
                PoolFilter::default().includes(pool),
                "{pool} missing from the default filter"
            );
        }
    }

    /// Each pool has its own bit; setting one does not set another.
    ///
    /// The bits come from the enum's discriminants, so a variant reordered or
    /// inserted mid-list must still keep the pools distinct.
    #[test]
    fn each_pool_is_filtered_independently() {
        for pool in ShieldedPool::ALL {
            let filter = PoolFilter::none().with_pool(pool);

            for other in ShieldedPool::ALL {
                assert_eq!(
                    filter.includes(other),
                    other == pool,
                    "adding {pool} should not have changed {other}"
                );
            }
        }
    }

    #[test]
    fn pools_can_be_added_one_at_a_time() {
        let filter = PoolFilter::none()
            .with_pool(ShieldedPool::Orchard)
            .with_transparent();
        assert!(filter.includes(ShieldedPool::Orchard));
        assert!(filter.includes_transparent());
        assert!(!filter.includes(ShieldedPool::Sapling));
    }

    /// Nullifiers-only keeps the pools and transparent choice, drops outputs.
    #[test]
    fn nullifiers_only_drops_outputs_and_keeps_the_pools() {
        let filter = PoolFilter::default().nullifiers_only();
        assert!(!filter.includes_outputs());
        for pool in ShieldedPool::ALL {
            assert!(filter.includes(pool), "{pool}");
        }
        assert!(!filter.includes_transparent());
        assert!(PoolFilter::all().nullifiers_only().includes_transparent());
    }
}
