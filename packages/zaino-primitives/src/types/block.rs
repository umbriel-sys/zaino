//! Block and block header.

use super::script::Script;
use super::transaction::Transaction;
use super::{
    BlockCommitments, BlockHash, BlockTime, CompactDifficulty, EquihashNonce, EquihashSolution,
    Height, MerkleRoot, TreeSize,
};

/// Block header — every consensus field, plus the hash and height that name
/// the block.
///
/// Zaino does not validate proof of work, but the header is carried whole
/// rather than as the subset an index happens to read: a consumer that
/// re-serializes a block, or persists one, needs the fields the block hash
/// commits to. `version` and `solution` are here for that reason alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockHeader {
    /// Block hash (double-SHA256 of the serialized header).
    pub hash: BlockHash,
    /// Block version number.
    pub version: u32,
    /// Previous block's hash.
    pub prev_hash: BlockHash,
    /// Block height.
    pub height: Height,
    /// Timestamp when mined.
    pub time: BlockTime,
    /// Merkle root of transaction tree.
    pub merkle_root: MerkleRoot,
    /// Block commitments field (hashFinalSaplingRoot / hashBlockCommitments).
    pub block_commitments: BlockCommitments,
    /// Compact difficulty target (nBits).
    pub bits: CompactDifficulty,
    /// Equihash nonce.
    pub nonce: EquihashNonce,
    /// Equihash proof-of-work solution.
    pub solution: EquihashSolution,
}

/// A complete block as the validator holds it: header + transactions.
///
/// This is the domain-level block — not a wire format. Adapters parse from
/// their wire format (hex RPC, ReadState, etc.) into this type. It carries
/// nothing the block's bytes do not: cumulative tree sizes are indexed
/// state, answered by the tree-roots ports and the chain-metadata index, and
/// a compact block gets its [`ChainMetadata`] from there.
///
/// Transaction position is the block's to know, not the transaction's: a
/// transaction's slot — and so whether it is the coinbase — is read from the
/// order of [`transactions`](Self::transactions), with [`coinbase`](Self::coinbase)
/// as the named accessor for position 0. Prefer [`try_new`](Self::try_new) over a
/// struct literal: it rejects an empty transaction list, the one whole-block
/// invariant that outlives the removal of the per-transaction index (a block
/// always contains at least its coinbase).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    /// Block header.
    pub header: BlockHeader,
    /// Transactions in block order, fixed at construction.
    transactions: Vec<Transaction>,
    /// The block's serialized length in bytes.
    size: u32,
}

/// A [`Block`] could not be constructed from the given parts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum BlockError {
    /// The transaction list was empty. Every block mines a coinbase, so a
    /// block with no transactions is malformed.
    #[error("block has no transactions; a block must contain at least the coinbase")]
    NoTransactions,
}

impl Block {
    /// Assemble a block from its parts, rejecting a malformed transaction list.
    ///
    /// The only check is non-emptiness: a block always contains at least its
    /// coinbase. With transaction position derived from list order rather than
    /// stored per transaction, there is no index-versus-slot agreement left to
    /// validate — the order *is* the position. `size` is the length of the
    /// bytes the block was parsed from.
    pub fn try_new(
        header: BlockHeader,
        mut transactions: Vec<Transaction>,
        size: u32,
    ) -> Result<Self, BlockError> {
        if transactions.is_empty() {
            return Err(BlockError::NoTransactions);
        }
        // a block is held as long as the window is deep, so its thousands of
        // scripts are one allocation, not one each
        let outputs = transactions
            .iter_mut()
            .flat_map(|tx| &mut tx.transparent.outputs);
        Script::pack(outputs.map(|output| &mut output.script));
        Ok(Self {
            header,
            transactions,
            size,
        })
    }

    /// The transactions in block order.
    pub fn transactions(&self) -> &[Transaction] {
        &self.transactions
    }

    /// The block's serialized length in bytes (`getblock`'s `size`).
    pub fn size(&self) -> u32 {
        self.size
    }

    /// Whether the header's merkle root commits to these transactions.
    pub fn merkle_root_matches(&self) -> bool {
        let txids = self.transactions.iter().map(|tx| <[u8; 32]>::from(tx.txid));
        MerkleRoot::of(txids) == self.header.merkle_root
    }

    /// The coinbase transaction — the first in block order.
    ///
    /// Position is the sole authority for coinbase-ness: the coinbase is
    /// consensus-guaranteed to be transaction 0. Returns `None` only for an
    /// empty transaction list, which [`try_new`](Self::try_new) rejects at
    /// construction.
    pub fn coinbase(&self) -> Option<&Transaction> {
        self.transactions.first()
    }
}

/// Chain-level metadata attached to a block.
///
/// Sizes are plain counts, not `Option`: a pool that is not yet active at this
/// block has contributed no notes, so its cumulative size is genuinely `0`.
/// This differs from [`TreeRoots`](super::TreeRoots), where an absent root and
/// a zero root are distinct facts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChainMetadata {
    /// Cumulative Sapling note commitment tree size after this block.
    pub sapling_tree_size: TreeSize,
    /// Cumulative Orchard note commitment tree size after this block.
    pub orchard_tree_size: TreeSize,
    /// Cumulative Ironwood note commitment tree size after this block (NU6.3).
    pub ironwood_tree_size: TreeSize,
}

impl From<super::BlockTreeSizes> for ChainMetadata {
    fn from(sizes: super::BlockTreeSizes) -> Self {
        // a pool the validator left out holds no notes
        let size = |listed: Option<TreeSize>| listed.unwrap_or(TreeSize::ZERO);
        Self {
            sapling_tree_size: size(sizes.sapling),
            orchard_tree_size: size(sizes.orchard),
            ironwood_tree_size: size(sizes.ironwood),
        }
    }
}

impl ChainMetadata {
    /// Every pool size zero.
    pub const ZERO: Self = Self {
        sapling_tree_size: TreeSize::ZERO,
        orchard_tree_size: TreeSize::ZERO,
        ironwood_tree_size: TreeSize::ZERO,
    };

    /// Builds from the Sapling, Orchard, and Ironwood cumulative sizes.
    pub fn new(
        sapling_tree_size: impl Into<TreeSize>,
        orchard_tree_size: impl Into<TreeSize>,
        ironwood_tree_size: impl Into<TreeSize>,
    ) -> Self {
        Self {
            sapling_tree_size: sapling_tree_size.into(),
            orchard_tree_size: orchard_tree_size.into(),
            ironwood_tree_size: ironwood_tree_size.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{EquihashSolution, Height, TransactionId};

    fn header() -> BlockHeader {
        BlockHeader {
            hash: [0u8; 32].into(),
            version: 4,
            prev_hash: [0u8; 32].into(),
            height: Height::try_from(1).expect("a valid height"),
            time: 0,
            merkle_root: [0u8; 32].into(),
            block_commitments: [0u8; 32].into(),
            bits: CompactDifficulty::try_from_bits(0x2007_ffff)
                .expect("the regtest difficulty threshold is valid"),
            nonce: [0u8; 32],
            solution: EquihashSolution::Regtest([0u8; 36]),
        }
    }

    fn tx(tag: u8) -> Transaction {
        Transaction {
            txid: TransactionId::from([tag; 32]),
            transparent: Default::default(),
            sprout: Default::default(),
            sapling: Default::default(),
            orchard: Default::default(),
            ironwood: Default::default(),
            v7: None,
        }
    }

    /// Every output keeps its script, and the block's are in one allocation.
    #[test]
    fn a_blocks_scripts_share_one_allocation() {
        let scripts: Vec<Vec<u8>> = vec![vec![1; 25], Vec::new(), vec![2; 23], vec![3; 9_000]];
        let output = |script: &Vec<u8>| crate::types::TransparentOutput {
            value: crate::types::Zatoshis::ZERO,
            script: Script::new(script.clone()),
        };
        let mut transactions = vec![tx(1), tx(2), tx(3)];
        transactions[0].transparent.outputs = scripts[..1].iter().map(output).collect();
        transactions[2].transparent.outputs = scripts[1..].iter().map(output).collect();
        let block = Block::try_new(header(), transactions, 1_487).expect("a block");
        let packed: Vec<&Script> = block
            .transactions()
            .iter()
            .flat_map(|tx| &tx.transparent.outputs)
            .map(|output| &output.script)
            .collect();
        let bytes: Vec<Vec<u8>> = packed.iter().map(|s| s.as_bytes().to_vec()).collect();
        assert_eq!(bytes, scripts);
        let filled: Vec<_> = packed
            .iter()
            .map(|script| script.as_bytes())
            .filter(|bytes| !bytes.is_empty())
            .collect();
        for pair in filled.windows(2) {
            assert_eq!(pair[0].as_ptr_range().end, pair[1].as_ptr(), "adjacent");
        }
    }

    #[test]
    fn try_new_rejects_an_empty_transaction_list() {
        let result = Block::try_new(header(), Vec::new(), 1_487);

        assert_eq!(result.unwrap_err(), BlockError::NoTransactions);
    }

    #[test]
    fn try_new_accepts_a_block_with_a_coinbase() {
        let block = Block::try_new(header(), vec![tx(0), tx(1)], 1_487)
            .expect("a non-empty block is valid");

        assert_eq!(block.transactions.len(), 2);
        assert_eq!(block.size(), 1_487);
    }

    /// Coinbase-ness is positional: the coinbase is transaction 0, read from
    /// block order, never from a field on the transaction. A block whose
    /// transactions are supplied in some order reports whatever sits at
    /// position 0 as its coinbase — there is no stored index that could name a
    /// different one.
    #[test]
    fn coinbase_is_the_first_transaction_by_position() {
        let coinbase = tx(0xcb);
        let coinbase_txid = coinbase.txid;

        let block = Block::try_new(header(), vec![coinbase, tx(0x11)], 1_487)
            .expect("a non-empty block is valid");

        assert_eq!(
            block
                .coinbase()
                .expect("a non-empty block has a coinbase")
                .txid,
            coinbase_txid
        );
    }
}
