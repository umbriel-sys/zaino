//! The fold input: a block with its transparent inputs' prevouts (where
//! resolved), its consensus branch, and the note commitment frontiers it
//! produced.

pub use zaino_primitives::types::NoteFrontier;
use zaino_primitives::types::{
    BlockHeader, BlockRef, ConsensusBranchId, InputList, PoolBalances, PositiveFeeDelta, PqOutput,
    PreIndexCompactTx, ShieldedPool, Transaction, TransparentCoin, TransparentOutput, TreeRootInfo,
    TreeRoots, Zatoshis,
};

use crate::index::FoldError;

/// A block as every index folds it.
///
/// Built only through [`try_new`](Self::try_new), so a live `FoldBlock` has
/// at least one transaction, a coinbase spending nothing, exactly one
/// prevout per transparent input, and frontiers and subtree roots that agree
/// with its tree sizes: a fold never reads.
#[derive(Debug, Clone)]
pub struct FoldBlock {
    header: BlockHeader,
    size: u32,
    branch: Option<ConsensusBranchId>,
    transactions: Vec<FoldTx>,
    tree_roots: TreeRoots,
    frontiers: PoolFrontiers,
    subtrees: Vec<CompletedSubtree>,
}

/// What a [`FoldBlock`] is made of.
#[derive(Debug, Clone)]
pub struct FoldBlockParts {
    /// The header.
    pub header: BlockHeader,
    /// The block's serialized length in bytes.
    pub size: u32,
    /// The consensus branch the block was mined under, from the validator's
    /// schedule (`branch_at`); `None` before Overwinter.
    pub branch: Option<ConsensusBranchId>,
    /// Transactions in block order, the coinbase first.
    pub transactions: Vec<FoldTx>,
    /// Commitment tree roots and sizes after the block.
    pub tree_roots: TreeRoots,
    /// Each pool's frontier after the block, given only where the block
    /// added notes to that pool.
    pub frontiers: PoolFrontiers,
    /// The 2¹⁶-leaf subtrees the block completed.
    pub subtrees: Vec<CompletedSubtree>,
}

/// Per pool, the frontier after a block that changed that pool's tree.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PoolFrontiers {
    /// Sapling.
    pub sapling: Option<NoteFrontier>,
    /// Orchard.
    pub orchard: Option<NoteFrontier>,
    /// Ironwood.
    pub ironwood: Option<NoteFrontier>,
}

impl PoolFrontiers {
    /// `pool`'s frontier.
    pub fn get(&self, pool: ShieldedPool) -> Option<&NoteFrontier> {
        match pool {
            ShieldedPool::Sapling => self.sapling.as_ref(),
            ShieldedPool::Orchard => self.orchard.as_ref(),
            ShieldedPool::Ironwood => self.ironwood.as_ref(),
        }
    }
}

/// A 2¹⁶-leaf subtree a block completed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompletedSubtree {
    /// Its pool.
    pub pool: ShieldedPool,
    /// Its index: it holds leaves `index · 2¹⁶ ..= (index + 1) · 2¹⁶ − 1`.
    pub index: u64,
    /// Its root.
    pub root: [u8; 32],
}

/// Leaves in one completed subtree.
pub(crate) const SUBTREE_LEAVES: u64 = 1 << 16;

/// A transaction in a [`FoldBlock`]: its compact form, pool balances and,
/// where resolved, the outputs its transparent inputs spend, in input order.
#[derive(Debug, Clone)]
pub struct FoldTx {
    compact: PreIndexCompactTx,
    balances: PoolBalances,
    /// The fee a v7 transaction states; `None` before v7, where it is implied.
    stated_fee: Option<Zatoshis>,
    prevouts: Option<Prevouts>,
}

/// What a transaction's inputs spend: a legacy coin per legacy input and a
/// PQ coin per PQ input, each in its list's order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Prevouts {
    legacy: Vec<TransparentOutput>,
    pq: Vec<PqOutput>,
}

/// Why parts do not make a [`FoldBlock`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FoldBlockError {
    /// No transactions; every block mines a coinbase.
    #[error("block has no transactions")]
    NoTransactions,
    /// A v7 transaction whose fee delta has the wrong sign for a fee paid.
    #[error("v7 fee: {0}")]
    Fee(#[from] PositiveFeeDelta),
    /// The first transaction spends transparent inputs, so it is no coinbase.
    #[error("coinbase spends {inputs} transparent inputs")]
    CoinbaseSpends {
        /// Its inputs, legacy and PQ.
        inputs: usize,
    },
    /// Prevouts do not pair one-to-one with the inputs of one list.
    #[error("{prevouts} prevouts for {inputs} {list:?} transparent inputs")]
    Prevouts {
        /// The input list.
        list: InputList,
        /// The transaction's inputs in that list.
        inputs: usize,
        /// The prevouts given for it.
        prevouts: usize,
    },
    /// An input spends a coin of the other kind: inconsistent validator
    /// data (ZIP 273: a legacy input spends a legacy coin, a PQ input a PQ
    /// coin).
    #[error("{list:?} input {input} spends a coin of the other kind")]
    CoinKind {
        /// The input's list.
        list: InputList,
        /// Its position in that list.
        input: usize,
    },
    /// A frontier for a pool with no tree, or not matching its tree size.
    #[error("{pool} frontier does not match the block's tree")]
    Frontier {
        /// The pool.
        pool: ShieldedPool,
    },
    /// A completed subtree past the block's tree size.
    #[error("{pool} subtree {index} is not complete at the block's tree size")]
    Subtree {
        /// The pool.
        pool: ShieldedPool,
        /// The subtree's index.
        index: u64,
    },
    /// An action without its output: a nullifiers-only read, not a block.
    #[error("{pool} action without its output")]
    ActionWithoutOutput {
        /// The pool.
        pool: ShieldedPool,
    },
}

impl FoldBlock {
    /// A block from its parts, checked.
    pub fn try_new(parts: FoldBlockParts) -> Result<Self, FoldBlockError> {
        let FoldBlockParts {
            header,
            size,
            branch,
            transactions,
            tree_roots,
            frontiers,
            subtrees,
        } = parts;
        // the coinbase is the first transaction, whatever its version
        let coinbase = transactions.first().ok_or(FoldBlockError::NoTransactions)?;
        let compact = &coinbase.compact;
        let inputs = compact.transparent_inputs.iter().chain(&compact.pq_inputs);
        let inputs = inputs.count();
        if inputs != 0 {
            return Err(FoldBlockError::CoinbaseSpends { inputs });
        }
        for pool in ShieldedPool::ALL {
            let size = pool_root(&tree_roots, pool).map(|info| u64::from(info.size.get()));
            match (frontiers.get(pool), size) {
                (None, _) => {}
                (Some(frontier), Some(size)) if frontier.position.checked_add(1) == Some(size) => {
                    let expected = frontier.position.count_ones();
                    if frontier.ommers.len() != usize::try_from(expected).unwrap_or(usize::MAX) {
                        return Err(FoldBlockError::Frontier { pool });
                    }
                }
                (Some(_), _) => return Err(FoldBlockError::Frontier { pool }),
            }
        }
        for subtree in &subtrees {
            let size = pool_root(&tree_roots, subtree.pool).map(|info| u64::from(info.size.get()));
            let needed = subtree
                .index
                .checked_add(1)
                .and_then(|count| count.checked_mul(SUBTREE_LEAVES));
            match (needed, size) {
                (Some(needed), Some(size)) if needed <= size => {}
                _ => {
                    return Err(FoldBlockError::Subtree {
                        pool: subtree.pool,
                        index: subtree.index,
                    })
                }
            }
        }
        Ok(Self {
            header,
            size,
            branch,
            transactions,
            tree_roots,
            frontiers,
            subtrees,
        })
    }

    /// The header.
    pub fn header(&self) -> &BlockHeader {
        &self.header
    }

    /// The block's serialized length in bytes.
    pub fn size(&self) -> u32 {
        self.size
    }

    /// The consensus branch the block was mined under; `None` before
    /// Overwinter.
    pub fn branch(&self) -> Option<ConsensusBranchId> {
        self.branch
    }

    /// Each pool's frontier, where this block changed its tree.
    pub fn frontiers(&self) -> &PoolFrontiers {
        &self.frontiers
    }

    /// The subtrees this block completed.
    pub fn subtrees(&self) -> &[CompletedSubtree] {
        &self.subtrees
    }

    /// This block's height and hash.
    pub fn reference(&self) -> BlockRef {
        BlockRef {
            hash: self.header.hash,
            height: self.header.height,
        }
    }

    /// Transactions in block order; the first is the coinbase.
    pub fn transactions(&self) -> &[FoldTx] {
        &self.transactions
    }

    /// Commitment tree roots and sizes after this block.
    pub fn tree_roots(&self) -> &TreeRoots {
        &self.tree_roots
    }
}

/// `pool`'s root and size in `roots`.
pub(crate) fn pool_root(roots: &TreeRoots, pool: ShieldedPool) -> Option<&TreeRootInfo> {
    match pool {
        ShieldedPool::Sapling => roots.sapling.as_ref(),
        ShieldedPool::Orchard => roots.orchard.as_ref(),
        ShieldedPool::Ironwood => roots.ironwood.as_ref(),
    }
}

/// Whether `block` is the genesis block, whose coinbase outputs consensus
/// makes unspendable.
pub(crate) fn is_genesis(block: &FoldBlock) -> bool {
    u32::from(block.header.height) == 0
}

impl FoldTx {
    /// A transaction from its parts; `prevouts`, `None` where not resolved,
    /// pairs with the compact form's transparent inputs.
    pub fn try_new(
        compact: PreIndexCompactTx,
        balances: PoolBalances,
        prevouts: Option<Vec<TransparentOutput>>,
    ) -> Result<Self, FoldBlockError> {
        for (pool, actions) in [
            (ShieldedPool::Orchard, &compact.orchard_actions),
            (ShieldedPool::Ironwood, &compact.ironwood_actions),
        ] {
            if actions.iter().any(|action| action.output.is_none()) {
                return Err(FoldBlockError::ActionWithoutOutput { pool });
            }
        }
        let unresolved = Self {
            compact,
            balances,
            stated_fee: None,
            prevouts: None,
        };
        match prevouts {
            Some(legacy) => unresolved.resolved(Prevouts {
                legacy,
                pq: Vec::new(),
            }),
            None => Ok(unresolved),
        }
    }

    /// This transaction with `prevouts`, checked to pair one-to-one with
    /// each input list.
    fn resolved(self, prevouts: Prevouts) -> Result<Self, FoldBlockError> {
        let lists = [
            (
                InputList::Legacy,
                self.compact.transparent_inputs.len(),
                prevouts.legacy.len(),
            ),
            (
                InputList::Pq,
                self.compact.pq_inputs.len(),
                prevouts.pq.len(),
            ),
        ];
        for (list, inputs, prevouts) in lists {
            if inputs != prevouts {
                return Err(FoldBlockError::Prevouts {
                    list,
                    inputs,
                    prevouts,
                });
            }
        }
        Ok(Self {
            prevouts: Some(prevouts),
            ..self
        })
    }

    /// This transaction with its legacy inputs' `prevouts` resolved; one
    /// with PQ inputs needs [`with_coins`](Self::with_coins).
    pub fn with_prevouts(self, prevouts: Vec<TransparentOutput>) -> Result<Self, FoldBlockError> {
        self.resolved(Prevouts {
            legacy: prevouts,
            pq: Vec::new(),
        })
    }

    /// This transaction with every input's spent coin resolved: `coins`
    /// pairs with the legacy inputs, then the PQ inputs. A coin of the other
    /// kind is refused.
    pub fn with_coins(self, coins: Vec<TransparentCoin>) -> Result<Self, FoldBlockError> {
        let legacy_inputs = self.compact.transparent_inputs.len();
        let mut prevouts = Prevouts::default();
        for (at, coin) in coins.into_iter().enumerate() {
            match (coin, at.checked_sub(legacy_inputs)) {
                (TransparentCoin::Legacy(output), None) => prevouts.legacy.push(output),
                (TransparentCoin::Pq(output), Some(_)) => prevouts.pq.push(output),
                (TransparentCoin::Pq(_), None) => {
                    return Err(FoldBlockError::CoinKind {
                        list: InputList::Legacy,
                        input: at,
                    })
                }
                (TransparentCoin::Legacy(_), Some(input)) => {
                    return Err(FoldBlockError::CoinKind {
                        list: InputList::Pq,
                        input,
                    })
                }
            }
        }
        self.resolved(prevouts)
    }

    /// A parsed transaction with its spent coins (see
    /// [`with_coins`](Self::with_coins)), `None` where not resolved. A v7
    /// transaction's stated fee is kept.
    pub fn from_transaction(
        tx: &Transaction,
        coins: Option<Vec<TransparentCoin>>,
    ) -> Result<Self, FoldBlockError> {
        let unresolved = Self {
            stated_fee: tx.v7.as_ref().map(|v7| v7.fee_paid()).transpose()?,
            ..Self::try_new(PreIndexCompactTx::from(tx), tx.pool_balances(), None)?
        };
        match coins {
            Some(coins) => unresolved.with_coins(coins),
            None => Ok(unresolved),
        }
    }

    /// The fee a v7 transaction states; `None` before v7.
    pub fn stated_fee(&self) -> Option<Zatoshis> {
        self.stated_fee
    }

    /// The compact form: txid, transparent inputs and outputs, shielded
    /// spends and outputs.
    pub fn compact(&self) -> &PreIndexCompactTx {
        &self.compact
    }

    /// Per-pool value balances.
    pub fn balances(&self) -> PoolBalances {
        self.balances
    }

    /// What each legacy transparent input spends, in input order; `None`
    /// where not resolved.
    pub fn prevouts(&self) -> Option<&[TransparentOutput]> {
        self.prevouts
            .as_ref()
            .map(|prevouts| prevouts.legacy.as_slice())
    }

    /// What each PQ input spends, in PQ input order; `None` where not
    /// resolved.
    pub fn pq_prevouts(&self) -> Option<&[PqOutput]> {
        self.prevouts
            .as_ref()
            .map(|prevouts| prevouts.pq.as_slice())
    }

    /// The legacy prevouts `index`'s fold reads, or
    /// [`FoldError::Unresolved`].
    pub(crate) fn resolved_prevouts(
        &self,
        index: &'static str,
    ) -> Result<&[TransparentOutput], FoldError> {
        self.prevouts().ok_or(FoldError::Unresolved { index })
    }

    /// The PQ prevouts `index`'s fold reads, or [`FoldError::Unresolved`].
    pub(crate) fn resolved_pq_prevouts(
        &self,
        index: &'static str,
    ) -> Result<&[PqOutput], FoldError> {
        self.pq_prevouts().ok_or(FoldError::Unresolved { index })
    }
}

#[cfg(test)]
mod tests {
    use zaino_primitives::types::{
        Script, TransactionId, TransparentInput, TreeRoot, TreeSize, Zatoshis,
    };

    use super::*;
    use crate::testing::{block, parts, tx};

    fn input() -> TransparentInput {
        TransparentInput {
            prev_txid: TransactionId::from([1; 32]),
            prev_index: 0,
        }
    }

    fn output() -> TransparentOutput {
        TransparentOutput {
            value: Zatoshis::new(5).expect("in range"),
            script: Script::from(vec![0x51]),
        }
    }

    /// Prevouts pair one-to-one with inputs; a coinbase spends nothing; a
    /// block mines at least its coinbase.
    #[test]
    fn parts_that_do_not_pair_are_refused() {
        let mut spending = tx(1).compact;
        spending.transparent_inputs.push(input());
        assert_eq!(
            FoldTx::try_new(spending.clone(), PoolBalances::default(), Some(Vec::new())).err(),
            Some(FoldBlockError::Prevouts {
                list: InputList::Legacy,
                inputs: 1,
                prevouts: 0
            })
        );
        let unresolved = FoldTx::try_new(spending.clone(), PoolBalances::default(), None)
            .expect("unresolved prevouts are not checked");
        assert_eq!(unresolved.prevouts(), None);
        let spender = FoldTx::try_new(spending, PoolBalances::default(), Some(vec![output()]))
            .expect("paired");

        let header = block(1).header().clone();
        assert_eq!(
            FoldBlock::try_new(parts(header.clone(), Vec::new())).err(),
            Some(FoldBlockError::NoTransactions)
        );
        assert_eq!(
            FoldBlock::try_new(parts(header.clone(), vec![spender.clone()])).err(),
            Some(FoldBlockError::CoinbaseSpends { inputs: 1 })
        );
        let ok = FoldBlock::try_new(parts(header, vec![tx(0), spender])).expect("valid");
        assert_eq!(ok.transactions()[1].prevouts(), Some(&[output()][..]));
    }

    /// A v7 transaction keeps the fee it states; a positive fee delta is
    /// refused; an earlier version states none.
    #[test]
    fn a_v7_transaction_keeps_its_stated_fee() {
        use zaino_primitives::types::{SignedZatoshis, V7Data, ValuePoolDeltas};
        let v7 = |fee: i64| zaino_primitives::types::Transaction {
            txid: TransactionId::from([1; 32]),
            transparent: Default::default(),
            sprout: Default::default(),
            sapling: Default::default(),
            orchard: Default::default(),
            ironwood: Default::default(),
            v7: Some(V7Data {
                deltas: ValuePoolDeltas {
                    fee: SignedZatoshis::try_new(fee).expect("in range"),
                    ..ValuePoolDeltas::default()
                },
                coinbase: None,
            }),
        };
        let stated = FoldTx::from_transaction(&v7(-700), None).expect("valid");
        assert_eq!(stated.stated_fee().map(u64::from), Some(700));
        let resolved = stated.with_prevouts(Vec::new()).expect("no inputs");
        assert_eq!(resolved.stated_fee().map(u64::from), Some(700));
        assert!(matches!(
            FoldTx::from_transaction(&v7(5), None),
            Err(FoldBlockError::Fee(_))
        ));
        assert_eq!(tx(1).stated_fee(), None);
    }

    /// Coins pair with the legacy inputs, then the PQ inputs, each of its
    /// input's kind; a PQ input is no coinbase's.
    #[test]
    fn coins_pair_with_both_input_lists() {
        use zaino_primitives::types::{PqLock, PqOutput};
        let pq = PqOutput {
            value: Zatoshis::new(9).expect("in range"),
            lock: PqLock {
                format: 0,
                scheme: 1,
                commitment: [3; 32],
            },
        };
        let mut spending = tx(1).compact;
        spending.transparent_inputs.push(input());
        spending.pq_inputs.push(input());
        let unresolved =
            || FoldTx::try_new(spending.clone(), PoolBalances::default(), None).expect("valid");
        let legacy = TransparentCoin::Legacy(output());
        let paired = unresolved()
            .with_coins(vec![legacy.clone(), TransparentCoin::Pq(pq)])
            .expect("paired");
        assert_eq!(paired.prevouts(), Some(&[output()][..]));
        assert_eq!(paired.pq_prevouts(), Some(&[pq][..]));
        assert_eq!(
            unresolved()
                .with_coins(vec![TransparentCoin::Pq(pq), TransparentCoin::Pq(pq)])
                .err(),
            Some(FoldBlockError::CoinKind {
                list: InputList::Legacy,
                input: 0
            })
        );
        assert_eq!(
            unresolved().with_coins(vec![legacy.clone(), legacy]).err(),
            Some(FoldBlockError::CoinKind {
                list: InputList::Pq,
                input: 0
            })
        );
        assert_eq!(
            unresolved().with_prevouts(vec![output()]).err(),
            Some(FoldBlockError::Prevouts {
                list: InputList::Pq,
                inputs: 1,
                prevouts: 0
            })
        );

        let mut pq_only = tx(0).compact;
        pq_only.pq_inputs.push(input());
        let first = FoldTx::try_new(pq_only, PoolBalances::default(), None).expect("valid");
        let header = block(1).header().clone();
        assert_eq!(
            FoldBlock::try_new(parts(header, vec![first])).err(),
            Some(FoldBlockError::CoinbaseSpends { inputs: 1 })
        );
    }

    /// A frontier must match its pool's tree size and carry one ommer per 1
    /// bit of its position; a subtree must be complete at the tree size; a
    /// pool without a tree has neither.
    /// A nullifiers-only action is not fold input, in either action pool.
    #[test]
    fn an_action_without_its_output_is_refused() {
        let bare = zaino_primitives::types::CompactAction {
            nullifier: [7; 32].into(),
            output: None,
        };
        for pool in [ShieldedPool::Orchard, ShieldedPool::Ironwood] {
            let mut compact = tx(1).compact;
            match pool {
                ShieldedPool::Orchard => compact.orchard_actions.push(bare.clone()),
                _ => compact.ironwood_actions.push(bare.clone()),
            }
            assert_eq!(
                FoldTx::try_new(compact, PoolBalances::default(), None).err(),
                Some(FoldBlockError::ActionWithoutOutput { pool })
            );
        }
    }

    #[test]
    fn frontiers_and_subtrees_must_match_the_tree() {
        let sized = |size: u32| TreeRoots {
            sapling: Some(TreeRootInfo {
                root: TreeRoot::from([1; 32]),
                size: TreeSize::from(size),
            }),
            orchard: None,
            ironwood: None,
        };
        let frontier = |position: u64, ommers: usize| NoteFrontier {
            position,
            leaf: [2; 32],
            ommers: vec![[3; 32]; ommers],
        };
        let make = |roots: TreeRoots, frontiers: PoolFrontiers, subtrees: Vec<CompletedSubtree>| {
            FoldBlock::try_new(FoldBlockParts {
                tree_roots: roots,
                frontiers,
                subtrees,
                ..parts(block(1).header().clone(), vec![tx(0)])
            })
        };
        let sapling = |f| PoolFrontiers {
            sapling: Some(f),
            ..PoolFrontiers::default()
        };
        // Size 6 = position 5 = 0b101: two ommers.
        assert!(make(sized(6), sapling(frontier(5, 2)), vec![]).is_ok());
        let wrong = Some(FoldBlockError::Frontier {
            pool: ShieldedPool::Sapling,
        });
        assert_eq!(make(sized(6), sapling(frontier(5, 1)), vec![]).err(), wrong);
        assert_eq!(make(sized(7), sapling(frontier(5, 2)), vec![]).err(), wrong);
        let orchard = PoolFrontiers {
            orchard: Some(frontier(0, 0)),
            ..PoolFrontiers::default()
        };
        assert_eq!(
            make(sized(6), orchard, vec![]).err(),
            Some(FoldBlockError::Frontier {
                pool: ShieldedPool::Orchard
            })
        );
        let subtree = |index| CompletedSubtree {
            pool: ShieldedPool::Sapling,
            index,
            root: [4; 32],
        };
        assert!(make(sized(1 << 16), PoolFrontiers::default(), vec![subtree(0)]).is_ok());
        assert_eq!(
            make(
                sized((1 << 16) - 1),
                PoolFrontiers::default(),
                vec![subtree(0)]
            )
            .err(),
            Some(FoldBlockError::Subtree {
                pool: ShieldedPool::Sapling,
                index: 0
            })
        );
    }
}
