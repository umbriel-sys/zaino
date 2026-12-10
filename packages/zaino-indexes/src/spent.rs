//! I-09 `spent`: outpoint → the input that spent it.

use zaino_persistence::{BackendReader, Namespace, WriteOp};
use zaino_primitives::types::{BlockRef, BlockTxPosition, InputList, Outpoint};

use crate::block::FoldBlock;
use crate::codec::{self, outpoint_bytes, position_bytes, OUTPOINT_BYTES, POSITION_BYTES};
use crate::index::{check_extends, Fold, FoldError, Index};
use crate::layout::{Declared, Field, Layout, LayoutError};
use crate::schema::{NamespaceLayout, Schema};

/// The index's name: its directory and the name dependants use.
pub const NAME: &str = "spent";

const SPENT: Namespace = Namespace::new("spent");

/// An outpoint as a map key: txid, then output index big-endian.
pub const OUTPOINT: Declared<Layout> = Layout::new(
    "outpoint",
    1,
    &[Field::fixed("txid", 32), Field::fixed("index", 4)],
);
/// The spending input: height `u32`, tx index and input index `u16`
/// (D-62), big-endian, then its input list (0 legacy, 1 PQ). The input
/// index is its position in that list.
pub const SPENDER: Declared<Layout> = Layout::new(
    "spender",
    2,
    &[
        Field::fixed("height", 4),
        Field::fixed("tx_index", 2),
        Field::fixed("input", 2),
        Field::fixed("list", 1),
    ],
);
const LIST_LEGACY: u8 = 0;
const LIST_PQ: u8 = 1;
/// Unique: consensus spends an outpoint once.
const BY_OUTPOINT: Declared<NamespaceLayout> =
    NamespaceLayout::unique_map(SPENT, &OUTPOINT, &SPENDER);

/// The schema: one map, outpoint → spender.
pub const SCHEMA: Schema = Schema::new(NAME, 2, &[BY_OUTPOINT]);

/// The input that spent an outpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Spender {
    /// The spending transaction.
    pub position: BlockTxPosition,
    /// The input's position in its list.
    pub input: u32,
    /// The list it is in: a PQ input spends a PQ coin.
    pub list: InputList,
}

/// I-09.
pub struct Spent;

/// The last stored block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    /// The last stored block.
    pub tip: BlockRef,
}

impl Index for Spent {
    const SCHEMA: Schema = SCHEMA;
    const READS: &'static [&'static str] = &[crate::txids::NAME];
    const BUILDS_FROM: &'static [&'static str] = &[];
    type State = State;

    fn resume<R: BackendReader>(backend: &R) -> Result<Option<State>, FoldError> {
        Ok(backend.tip()?.map(|tip| State { tip }))
    }

    fn fold(state: Option<&State>, block: &FoldBlock) -> Result<Fold<State>, FoldError> {
        check_extends(NAME, state.map(|state| state.tip), block)?;
        let reference = block.reference();
        let mut ops = Vec::new();
        for (tx_index, tx) in (0u32..).zip(block.transactions()) {
            let position = BlockTxPosition::new(reference.height, tx_index);
            let compact = tx.compact();
            let legacy = (0u32..).zip(&compact.transparent_inputs);
            let pq = (0u32..).zip(&compact.pq_inputs);
            let inputs = legacy
                .map(|input| (LIST_LEGACY, input))
                .chain(pq.map(|input| (LIST_PQ, input)));
            for (list, (input, spent)) in inputs {
                let mut value = Vec::with_capacity(SPENDER?.fixed_len());
                value.extend_from_slice(&position_bytes(position)?);
                value.extend_from_slice(&codec::narrow("input", input)?.to_be_bytes());
                value.push(list);
                ops.push(WriteOp::Put {
                    namespace: SPENT,
                    key: outpoint_bytes(Outpoint {
                        txid: spent.prev_txid,
                        index: spent.prev_index,
                    })
                    .to_vec(),
                    value,
                });
            }
        }
        Ok(Fold {
            ops,
            next: State { tip: reference },
        })
    }
}

/// Typed reads over a backend holding this index.
#[derive(Debug, Clone)]
pub struct Reader<'a, R> {
    backend: &'a R,
}

impl<'a, R: BackendReader> Reader<'a, R> {
    /// Reads through `backend`.
    pub fn new(backend: &'a R) -> Self {
        Self { backend }
    }

    /// The input that spent `outpoint`; `None` if unspent as of the tip.
    pub fn spender(&self, outpoint: Outpoint) -> Result<Option<Spender>, FoldError> {
        let key = outpoint_bytes(outpoint);
        self.backend.with_value(SPENT, &key, spender)?.transpose()
    }

    /// [`spender`](Self::spender) for each outpoint, in order, one batch read.
    pub fn spenders(&self, outpoints: &[Outpoint]) -> Result<Vec<Option<Spender>>, FoldError> {
        let keys: Vec<[u8; OUTPOINT_BYTES]> =
            outpoints.iter().copied().map(outpoint_bytes).collect();
        let keys: Vec<&[u8]> = keys.iter().map(|key| key.as_slice()).collect();
        self.backend
            .get_batch(SPENT, &keys)?
            .into_iter()
            .map(|value| value.map(|bytes| spender(&bytes)).transpose())
            .collect()
    }
}

fn spender(bytes: &[u8]) -> Result<Spender, FoldError> {
    let expected = SPENDER?.fixed_len();
    let (position, input) =
        bytes
            .split_at_checked(POSITION_BYTES)
            .ok_or(LayoutError::FieldWidth {
                field: "spender",
                expected,
                actual: bytes.len(),
            })?;
    let [high, low, list] = codec::array::<3>(input, "input")?;
    Ok(Spender {
        position: codec::position(NAME, position)?,
        input: u32::from(u16::from_be_bytes([high, low])),
        list: match list {
            LIST_LEGACY => InputList::Legacy,
            LIST_PQ => InputList::Pq,
            other => {
                return Err(FoldError::continuity(
                    NAME,
                    format!("stored input list {other}"),
                ))
            }
        },
    })
}

#[cfg(test)]
mod tests {
    use zaino_persistence::{Backend as _, SchemaDigest};
    use zaino_primitives::types::{
        Height, PoolBalances, Script, TransactionId, TransparentInput, TransparentOutput, Zatoshis,
    };

    use super::*;
    use crate::block::FoldTx;
    use crate::testing::{backend, block_with, fold_all, tx};

    fn spending(n: u32, spends: &[(u8, u32)]) -> FoldTx {
        let mut compact = tx(n).compact().clone();
        compact.transparent_inputs = spends
            .iter()
            .map(|&(txid, index)| TransparentInput {
                prev_txid: TransactionId::from([txid; 32]),
                prev_index: index,
            })
            .collect();
        let prevouts = spends
            .iter()
            .map(|_| TransparentOutput {
                value: Zatoshis::new(1).expect("1"),
                script: Script::from(vec![]),
            })
            .collect();
        FoldTx::try_new(compact, PoolBalances::default(), Some(prevouts)).expect("paired")
    }

    fn outpoint(txid: u8, index: u32) -> Outpoint {
        Outpoint {
            txid: TransactionId::from([txid; 32]),
            index,
        }
    }

    /// Each spent outpoint names its spending input; an unspent one is absent.
    #[test]
    fn spenders_read_back_singly_and_batched() {
        let chain = [
            block_with(0, vec![tx(0)]),
            block_with(
                1,
                vec![
                    tx(1),
                    spending(2, &[(7, 0), (7, 1)]),
                    spending(3, &[(8, 4)]),
                ],
            ),
        ];
        let backend = backend(&SCHEMA);
        fold_all::<Spent>(&backend, &chain).expect("folded");
        let reader = backend.reader().expect("reader");
        let reader = Reader::new(&reader);
        let one = Height::try_from(1).expect("1");
        let at = |tx_index, input| Spender {
            position: BlockTxPosition::new(one, tx_index),
            input,
            list: InputList::Legacy,
        };
        assert_eq!(
            reader.spender(outpoint(7, 1)).expect("read"),
            Some(at(1, 1))
        );
        assert_eq!(
            reader
                .spenders(&[outpoint(7, 0), outpoint(9, 0), outpoint(8, 4)])
                .expect("batch"),
            vec![Some(at(1, 0)), None, Some(at(2, 0))]
        );
    }

    /// The schema digest every `spent_2` directory carries.
    #[test]
    fn the_schema_digest_is_golden() {
        const GOLDEN: [u8; 32] = [
            0xa0, 0x9e, 0xbd, 0xb2, 0xdb, 0xcc, 0xae, 0xb6, 0xe4, 0xda, 0xc4, 0x24, 0x85, 0x94,
            0x38, 0xdd, 0x17, 0x25, 0x4f, 0x0f, 0x7f, 0x9e, 0x39, 0x38, 0x78, 0x6a, 0x39, 0xef,
            0x4e, 0x34, 0xbe, 0x0a,
        ];
        let digest = SCHEMA.digest().expect("declared");
        assert_eq!(
            digest,
            SchemaDigest::new(GOLDEN),
            "{:02x?}",
            digest.as_bytes()
        );
        assert_eq!(SCHEMA.dir_name(), "spent_2");
    }

    /// Every declaration is valid, at the codec's widths.
    #[test]
    fn every_declaration_is_valid() {
        assert_eq!(OUTPOINT.expect("declared").fixed_len(), OUTPOINT_BYTES);
        assert_eq!(SPENDER.expect("declared").fixed_len(), POSITION_BYTES + 3);
        BY_OUTPOINT.expect("declared");
    }
}
