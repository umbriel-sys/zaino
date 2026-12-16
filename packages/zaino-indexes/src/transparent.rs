//! I-04 `transparent`: every transparent input and output by location, in
//! wire form (D-24c).
//!
//! Three columns, one record each per height:
//! - `t_layout`: per transaction, the cumulative counts through it of legacy
//!   inputs, legacy outputs, PQ inputs and PQ outputs, so a transaction's
//!   slice of the other two is two offsets;
//! - `t_in`: every input's prevout (txid, index), 36 bytes: per transaction
//!   its legacy inputs, then its PQ inputs;
//! - `t_out`: every output, per transaction its legacy outputs then its PQ
//!   outputs, which is the order of the one outpoint index space both kinds
//!   share (ZIP 273). Each is its kind, its value (`u64` little-endian),
//!   then a legacy output's script or a PQ output's format, scheme and
//!   commitment.
//!
//! The one transparent-by-location store: compact blocks compose their
//! transparent axis from it, and prevouts resolve through it.

use std::collections::BTreeMap;

use zaino_persistence::{sequence_key, BackendReader, Namespace, WriteOp};
use zaino_primitives::types::{
    BlockRef, BlockTxPosition, Height, OutputIndex, PqLock, PqOutput, Script, TransparentCoin,
    TransparentData, TransparentInput, TransparentOutput, Zatoshis,
};

use crate::block::FoldBlock;
use crate::codec::{
    self, elements, le_u32, le_u64, outpoint_bytes, var_ends_range, var_item_range, var_items,
    var_list, OUTPOINT_BYTES,
};
use crate::index::{check_extends, Fold, FoldError, Index};
use crate::layout::{Declared, Field, Layout, LayoutError};
use crate::schema::{NamespaceLayout, Schema};

/// The index's name: its directory and the name dependants use.
pub const NAME: &str = "transparent";

const T_LAYOUT: Namespace = Namespace::new("t_layout");
const T_IN: Namespace = Namespace::new("t_in");
const T_OUT: Namespace = Namespace::new("t_out");

/// Bytes of a `t_layout` element: legacy inputs, legacy outputs, PQ inputs
/// and PQ outputs through the transaction, `u32` little-endian each.
const SPAN_BYTES: usize = 16;
/// Bytes of an output's value, after its kind.
const VALUE_BYTES: usize = 8;
/// Bytes every output starts with: its kind, then its value.
const KIND_AND_VALUE_BYTES: usize = 9;
/// An output's kind, its first byte.
const KIND_LEGACY: u8 = 0;
const KIND_PQ: u8 = 1;
/// Bytes of a PQ output after its value: format, scheme, commitment.
const PQ_LOCK_BYTES: usize = 34;

/// Per transaction, cumulative counts of each input and output list.
pub const LAYOUT: Declared<Layout> = Layout::new(
    "t_layout",
    2,
    &[Field::fixed("count", 4), Field::var("spans")],
);
/// Every input's prevout, in block order.
pub const INPUTS: Declared<Layout> = Layout::new(
    "t_in",
    2,
    &[Field::fixed("count", 4), Field::var("prevouts")],
);
/// Every output, in block order: offsets then (kind, value, lock) items.
pub const OUTPUTS: Declared<Layout> = Layout::new(
    "t_out",
    2,
    &[Field::fixed("count", 4), Field::var("outputs")],
);
const COUNT: usize = 0;
const LIST: usize = 1;
/// Where every column's list starts: after its 4-byte count.
const LIST_START: usize = 4;

/// The schema: the three columns.
pub const SCHEMA: Schema = Schema::new(
    NAME,
    2,
    &[
        NamespaceLayout::sequence(T_LAYOUT, &LAYOUT),
        NamespaceLayout::sequence(T_IN, &INPUTS),
        NamespaceLayout::sequence(T_OUT, &OUTPUTS),
    ],
);

/// I-04.
pub struct Transparent;

/// The last stored block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    /// The last stored block.
    pub tip: BlockRef,
}

impl Index for Transparent {
    const SCHEMA: Schema = SCHEMA;
    const READS: &'static [&'static str] = &[];
    const BUILDS_FROM: &'static [&'static str] = &[];
    type State = State;

    fn resume<R: BackendReader>(backend: &R) -> Result<Option<State>, FoldError> {
        Ok(
            crate::index::resume_at_tip(NAME, backend, T_LAYOUT, "layout")?
                .map(|tip| State { tip }),
        )
    }

    fn fold(state: Option<&State>, block: &FoldBlock) -> Result<Fold<State>, FoldError> {
        check_extends(NAME, state.map(|state| state.tip), block)?;
        let mut spans = Vec::with_capacity(block.transactions().len().saturating_mul(SPAN_BYTES));
        let mut prevouts = Vec::new();
        let mut outputs = Vec::new();
        // legacy inputs, legacy outputs, PQ inputs, PQ outputs
        let mut through = [0usize; 4];
        for tx in block.transactions() {
            let compact = tx.compact();
            for input in compact.transparent_inputs.iter().chain(&compact.pq_inputs) {
                prevouts.extend_from_slice(&outpoint_bytes(outpoint(input)));
            }
            for output in &compact.transparent_outputs {
                let mut item = vec![KIND_LEGACY];
                item.extend_from_slice(&u64::from(output.value).to_le_bytes());
                item.extend_from_slice(output.script.as_bytes());
                outputs.push(item);
            }
            for (at, pq) in compact.pq_outputs.iter().enumerate() {
                // the shared index space is this column's order
                let index = compact.transparent_outputs.len().checked_add(at);
                if index.map(codec::count).transpose()? != Some(pq.index) {
                    return Err(FoldError::continuity(
                        NAME,
                        format!("PQ output {at} of {} is index {}", compact.txid, pq.index),
                    ));
                }
                let lock = pq.output.lock;
                let mut item = vec![KIND_PQ];
                item.extend_from_slice(&u64::from(pq.output.value).to_le_bytes());
                item.extend_from_slice(&[lock.format, lock.scheme]);
                item.extend_from_slice(&lock.commitment);
                outputs.push(item);
            }
            let added = [
                compact.transparent_inputs.len(),
                compact.transparent_outputs.len(),
                compact.pq_inputs.len(),
                compact.pq_outputs.len(),
            ];
            for (through, added) in through.iter_mut().zip(added) {
                *through = through.checked_add(added).ok_or(LayoutError::Overflow)?;
                spans.extend_from_slice(&codec::count(*through)?.to_le_bytes());
            }
        }
        let [legacy_inputs, legacy_outputs, pq_inputs, pq_outputs] = through;
        let inputs_through = legacy_inputs
            .checked_add(pq_inputs)
            .ok_or(LayoutError::Overflow)?;
        let outputs_through = legacy_outputs
            .checked_add(pq_outputs)
            .ok_or(LayoutError::Overflow)?;
        let items: Vec<&[u8]> = outputs.iter().map(Vec::as_slice).collect();
        let tx_count = codec::count(block.transactions().len())?;
        let reference = block.reference();
        let key = key(reference.height);
        let put = |namespace, value| WriteOp::Put {
            namespace,
            key: key.clone(),
            value,
        };
        Ok(Fold {
            ops: vec![
                put(
                    T_LAYOUT,
                    LAYOUT?.encode(&[&tx_count.to_le_bytes(), &spans])?,
                ),
                put(
                    T_IN,
                    INPUTS?.encode(&[&codec::count(inputs_through)?.to_le_bytes(), &prevouts])?,
                ),
                put(
                    T_OUT,
                    OUTPUTS?.encode(&[
                        &codec::count(outputs_through)?.to_le_bytes(),
                        &var_list(&items)?,
                    ])?,
                ),
            ],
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

    /// Every transaction's transparent inputs and outputs at `height`, in
    /// block order.
    pub fn transactions(&self, height: Height) -> Result<Option<Vec<TransparentData>>, FoldError> {
        let key = key(height);
        let Some(layout) = self.backend.get(T_LAYOUT, &key)? else {
            return Ok(None);
        };
        let (Some(inputs), Some(outputs)) = (
            self.backend.get(T_IN, &key)?,
            self.backend.get(T_OUT, &key)?,
        ) else {
            return Err(FoldError::continuity(
                NAME,
                format!("columns missing at {height}"),
            ));
        };
        let spans = elements(
            NAME,
            record_count(&LAYOUT?, &layout)?,
            LAYOUT?.field(&layout, LIST)?,
            SPAN_BYTES,
        )?;
        let prevouts = elements(
            NAME,
            record_count(&INPUTS?, &inputs)?,
            INPUTS?.field(&inputs, LIST)?,
            OUTPOINT_BYTES,
        )?
        .map(prevout)
        .collect::<Result<Vec<_>, _>>()?;
        let outputs = var_items(
            NAME,
            record_count(&OUTPUTS?, &outputs)?,
            OUTPUTS?.field(&outputs, LIST)?,
        )?
        .into_iter()
        .map(output)
        .collect::<Result<Vec<_>, _>>()?;
        let (mut prevouts, mut outputs) = (prevouts.into_iter(), outputs.into_iter());
        let mut before = [0usize; 4];
        let wrong_kind =
            || FoldError::continuity(NAME, format!("an output of the wrong kind at {height}"));
        spans
            .map(|span| {
                let through = span_parts(span)?;
                let mut counts = [0usize; 4];
                for ((count, before), through) in counts.iter_mut().zip(before).zip(through) {
                    *count = through.checked_sub(before).ok_or_else(|| {
                        FoldError::continuity(NAME, format!("layout runs backwards at {height}"))
                    })?;
                }
                let [legacy_inputs, legacy_outputs, pq_inputs, pq_outputs] = counts;
                let tx = TransparentData {
                    inputs: prevouts.by_ref().take(legacy_inputs).collect(),
                    pq_inputs: prevouts.by_ref().take(pq_inputs).collect(),
                    outputs: outputs
                        .by_ref()
                        .take(legacy_outputs)
                        .map(|coin| match coin {
                            TransparentCoin::Legacy(output) => Ok(output),
                            TransparentCoin::Pq(_) => Err(wrong_kind()),
                        })
                        .collect::<Result<_, _>>()?,
                    pq_outputs: outputs
                        .by_ref()
                        .take(pq_outputs)
                        .map(|coin| match coin {
                            TransparentCoin::Pq(output) => Ok(output),
                            TransparentCoin::Legacy(_) => Err(wrong_kind()),
                        })
                        .collect::<Result<_, _>>()?,
                };
                before = through;
                Ok(tx)
            })
            .collect::<Result<Vec<_>, FoldError>>()
            .and_then(
                |txs| match prevouts.next().is_none() && outputs.next().is_none() {
                    true => Ok(Some(txs)),
                    false => Err(FoldError::continuity(
                        NAME,
                        format!("columns disagree at {height}"),
                    )),
                },
            )
    }

    /// [`output`](Self::output) for each of `wanted`, in order, in height
    /// order: each height's layout and outputs read once, in place, however
    /// many are wanted there.
    pub fn outputs(
        &self,
        wanted: &[(BlockTxPosition, OutputIndex)],
    ) -> Result<Vec<Option<TransparentCoin>>, FoldError> {
        let mut by_height: BTreeMap<Height, Vec<usize>> = BTreeMap::new();
        for (slot, (position, _)) in wanted.iter().enumerate() {
            by_height.entry(position.height).or_default().push(slot);
        }
        let mut found = vec![None; wanted.len()];
        for (height, slots) in by_height {
            let key = key(height);
            // per wanted slot: the item its output is in the height's list
            let items = self.backend.with_value(T_LAYOUT, &key, |layout| {
                let spans: Vec<&[u8]> = elements(
                    NAME,
                    record_count(&LAYOUT?, layout)?,
                    LAYOUT?.field(layout, LIST)?,
                    SPAN_BYTES,
                )?
                .collect();
                slots
                    .iter()
                    .map(|slot| {
                        let Some((position, vout)) = wanted.get(*slot) else {
                            return Ok(None);
                        };
                        let tx = usize::try_from(position.tx_index)
                            .map_err(|_| LayoutError::Overflow)?;
                        let Some(own) = spans.get(tx) else {
                            return Ok(None);
                        };
                        let before = match tx.checked_sub(1).and_then(|at| spans.get(at)) {
                            Some(previous) => span_counts(previous)?.1,
                            None => 0,
                        };
                        let through = span_counts(own)?.1;
                        let vout = usize::try_from(*vout).map_err(|_| LayoutError::Overflow)?;
                        Ok(before
                            .checked_add(vout)
                            .filter(|item| *item < through)
                            .map(|item| (*slot, item)))
                    })
                    .collect::<Result<Vec<_>, FoldError>>()
            })?;
            let Some(items) = items.transpose()? else {
                continue;
            };
            let items: Vec<(usize, usize)> = items.into_iter().flatten().collect();
            if items.is_empty() {
                continue;
            }
            let read = self.backend.with_value(T_OUT, &key, |record| {
                let list = var_items(
                    NAME,
                    record_count(&OUTPUTS?, record)?,
                    OUTPUTS?.field(record, LIST)?,
                )?;
                items
                    .iter()
                    .map(|(slot, item)| {
                        let bytes = list.get(*item).ok_or_else(|| {
                            FoldError::continuity(
                                NAME,
                                format!("an output past the list at {height}"),
                            )
                        })?;
                        Ok((*slot, output(bytes)?))
                    })
                    .collect::<Result<Vec<_>, FoldError>>()
            })?;
            let Some(read) = read.transpose()? else {
                return Err(FoldError::continuity(
                    NAME,
                    format!("outputs missing at {height}"),
                ));
            };
            for (slot, output) in read {
                if let Some(found) = found.get_mut(slot) {
                    *found = Some(output);
                }
            }
        }
        Ok(found)
    }

    /// Output `vout` of the transaction at `position`, of either kind: `vout`
    /// is the outpoint index, legacy outputs then PQ outputs. A handful of field
    /// reads, never a whole record. `None` where there is no such output.
    pub fn output(
        &self,
        position: BlockTxPosition,
        vout: OutputIndex,
    ) -> Result<Option<TransparentCoin>, FoldError> {
        let key = key(position.height);
        let Some(tx_count) = self.count(T_LAYOUT, &LAYOUT?, &key)? else {
            return Ok(None);
        };
        if position.tx_index >= tx_count {
            return Ok(None);
        }
        let tx_index = usize::try_from(position.tx_index).map_err(|_| LayoutError::Overflow)?;
        let first = tx_index.saturating_sub(1);
        let wanted = LAYOUT?.element_range(LIST, first, SPAN_BYTES)?;
        let range = match tx_index {
            0 => wanted,
            _ => wanted.start..wanted.end.saturating_add(SPAN_BYTES),
        };
        let spans = self.range(T_LAYOUT, &key, range)?;
        let (before, through) = match spans.split_at_checked(SPAN_BYTES) {
            Some((previous, own)) if tx_index > 0 => {
                (span_counts(previous)?.1, span_counts(own)?.1)
            }
            _ => (0, span_counts(&spans)?.1),
        };
        let vout = usize::try_from(vout).map_err(|_| LayoutError::Overflow)?;
        let Some(item) = before.checked_add(vout).filter(|item| *item < through) else {
            return Ok(None);
        };
        let Some(output_count) = self.count(T_OUT, &OUTPUTS?, &key)? else {
            return Err(FoldError::continuity(
                NAME,
                format!("outputs missing at {}", position.height),
            ));
        };
        let ends = self.range(T_OUT, &key, var_ends_range(LIST_START, item)?)?;
        let item_range = var_item_range(LIST_START, output_count, item, &ends)?;
        output(&self.range(T_OUT, &key, item_range)?).map(Some)
    }

    fn count(
        &self,
        namespace: Namespace,
        layout: &Layout,
        key: &[u8],
    ) -> Result<Option<u32>, FoldError> {
        let range = layout.fixed_range(COUNT)?;
        match self.backend.get_bytes(namespace, key, range)? {
            Some(bytes) => Ok(Some(le_u32(&bytes, "count")?)),
            None => Ok(None),
        }
    }

    fn range(
        &self,
        namespace: Namespace,
        key: &[u8],
        range: core::ops::Range<usize>,
    ) -> Result<Vec<u8>, FoldError> {
        self.backend
            .get_bytes(namespace, key, range)?
            .ok_or_else(|| FoldError::continuity(NAME, "record vanished between reads"))
    }
}

fn key(height: Height) -> Vec<u8> {
    sequence_key(u64::from(height))
}

fn record_count(layout: &Layout, record: &[u8]) -> Result<u32, FoldError> {
    Ok(le_u32(layout.field(record, COUNT)?, "count")?)
}

fn outpoint(input: &TransparentInput) -> zaino_primitives::types::Outpoint {
    zaino_primitives::types::Outpoint {
        txid: input.prev_txid,
        index: input.prev_index,
    }
}

/// A span's four counts: legacy inputs, legacy outputs, PQ inputs, PQ
/// outputs.
fn span_parts(span: &[u8]) -> Result<[usize; 4], FoldError> {
    let span = codec::array::<SPAN_BYTES>(span, "span")?;
    let mut parts = [0usize; 4];
    for (part, bytes) in parts.iter_mut().zip(span.chunks_exact(4)) {
        *part = usize::try_from(le_u32(bytes, "span")?).map_err(|_| LayoutError::Overflow)?;
    }
    Ok(parts)
}

/// A span's inputs and outputs of both kinds: its transaction's end in the
/// `t_in` and `t_out` lists.
fn span_counts(span: &[u8]) -> Result<(usize, usize), FoldError> {
    let [legacy_inputs, legacy_outputs, pq_inputs, pq_outputs] = span_parts(span)?;
    let sum = |legacy: usize, pq: usize| legacy.checked_add(pq).ok_or(LayoutError::Overflow);
    Ok((
        sum(legacy_inputs, pq_inputs)?,
        sum(legacy_outputs, pq_outputs)?,
    ))
}

fn prevout(bytes: &[u8]) -> Result<TransparentInput, FoldError> {
    let (txid, index) = bytes.split_at_checked(32).ok_or(LayoutError::FieldWidth {
        field: "prevout",
        expected: OUTPOINT_BYTES,
        actual: bytes.len(),
    })?;
    let index = codec::array::<4>(index, "prev_index").map(u32::from_be_bytes)?;
    Ok(TransparentInput {
        prev_txid: codec::txid(txid)?,
        prev_index: index,
    })
}

fn output(bytes: &[u8]) -> Result<TransparentCoin, FoldError> {
    let truncated = LayoutError::Truncated {
        field: "output",
        needed: KIND_AND_VALUE_BYTES,
        len: bytes.len(),
    };
    let (kind, rest) = bytes.split_first().ok_or(truncated)?;
    let (value, lock) = rest.split_at_checked(VALUE_BYTES).ok_or(truncated)?;
    let value = le_u64(value, "value")?;
    let value = Zatoshis::new(value)
        .map_err(|_| FoldError::continuity(NAME, format!("stored value {value}")))?;
    match *kind {
        KIND_LEGACY => Ok(TransparentCoin::Legacy(TransparentOutput {
            value,
            script: Script::from(lock.to_vec()),
        })),
        KIND_PQ => {
            let lock = codec::array::<PQ_LOCK_BYTES>(lock, "pq_lock")?;
            let (header, commitment) = lock.split_at(2);
            let [format, scheme] = codec::array::<2>(header, "pq_lock")?;
            Ok(TransparentCoin::Pq(PqOutput {
                value,
                lock: PqLock {
                    format,
                    scheme,
                    commitment: codec::array::<32>(commitment, "commitment")?,
                },
            }))
        }
        other => Err(FoldError::continuity(
            NAME,
            format!("stored output kind {other}"),
        )),
    }
}

#[cfg(test)]
mod tests {
    use zaino_persistence::{Backend as _, SchemaDigest};
    use zaino_primitives::types::{PoolBalances, TransactionId};

    use super::*;
    use crate::block::FoldTx;
    use crate::testing::{backend, block_with, fold_all, tx};

    fn out(value: u64, script: &[u8]) -> TransparentOutput {
        TransparentOutput {
            value: Zatoshis::new(value).expect("in range"),
            script: Script::from(script.to_vec()),
        }
    }

    fn spend(txid: u8, index: u32) -> TransparentInput {
        TransparentInput {
            prev_txid: TransactionId::from([txid; 32]),
            prev_index: index,
        }
    }

    /// A transaction with `inputs` (prevouts are irrelevant to this index)
    /// and `outputs`.
    fn with(n: u32, inputs: Vec<TransparentInput>, outputs: Vec<TransparentOutput>) -> FoldTx {
        let mut compact = tx(n).compact().clone();
        let prevouts = inputs.iter().map(|_| out(1, b"p")).collect();
        compact.transparent_inputs = inputs;
        compact.transparent_outputs = outputs;
        FoldTx::try_new(compact, PoolBalances::default(), Some(prevouts)).expect("paired")
    }

    /// Whole-block and per-output reads return exactly what was folded,
    /// across coinbase, shielded-only and multi-input/output transactions.
    #[test]
    fn transparent_data_reads_back_by_block_and_by_output() {
        let txs = vec![
            with(0, vec![], vec![out(50, b"coinbase")]),
            with(1, vec![], vec![]),
            with(
                2,
                vec![spend(7, 0), spend(8, 3)],
                vec![out(5, b""), out(6, b"xy")],
            ),
            with(
                3,
                vec![spend(9, 1)],
                vec![out(u64::from(u32::MAX) + 1, b"big")],
            ),
        ];
        let block = block_with(0, txs);
        let backend = backend(&SCHEMA);
        fold_all::<Transparent>(&backend, std::slice::from_ref(&block)).expect("folded");
        let reader = backend.reader().expect("reader");
        let reader = Reader::new(&reader);

        let height = block.header().height;
        let expected: Vec<TransparentData> = block
            .transactions()
            .iter()
            .map(|tx| TransparentData {
                inputs: tx.compact().transparent_inputs.clone(),
                outputs: tx.compact().transparent_outputs.clone(),
                ..TransparentData::default()
            })
            .collect();
        let read = reader.transactions(height).expect("read").expect("present");
        assert_eq!(read.len(), expected.len());
        for (read, expected) in read.iter().zip(&expected) {
            assert_eq!(read.inputs, expected.inputs);
            assert_eq!(read.outputs, expected.outputs);
        }
        for (tx_index, tx) in (0u32..).zip(&expected) {
            let at = BlockTxPosition::new(height, tx_index);
            for (vout, output) in (0u32..).zip(&tx.outputs) {
                assert_eq!(
                    reader.output(at, vout).expect("read"),
                    Some(TransparentCoin::Legacy(output.clone()))
                );
            }
            let past = codec::count(tx.outputs.len()).expect("small");
            assert_eq!(reader.output(at, past).expect("read"), None);
        }
        assert_eq!(
            reader
                .output(BlockTxPosition::new(height, 4), 0)
                .expect("read"),
            None
        );
        let above = Height::try_from(1).expect("1");
        // batched: every output, one past each, a missing transaction and an
        // unknown height, shuffled and repeated, agree with the single reads
        let mut wanted = vec![(BlockTxPosition::new(above, 0), 0)];
        for (tx_index, tx) in (0u32..).zip(&expected) {
            let at = BlockTxPosition::new(height, tx_index);
            let past = codec::count(tx.outputs.len()).expect("small");
            wanted.extend((0..=past).rev().map(|vout| (at, vout)));
        }
        wanted.push((BlockTxPosition::new(height, 4), 0));
        wanted.push((BlockTxPosition::new(height, 2), 1));
        let singles: Vec<_> = wanted
            .iter()
            .map(|(at, vout)| reader.output(*at, *vout).expect("read"))
            .collect();
        assert_eq!(reader.outputs(&wanted).expect("read"), singles);
        assert!(reader.outputs(&[]).expect("read").is_empty());
        assert_eq!(
            reader
                .transactions(above)
                .expect("read")
                .map(|txs| txs.len()),
            None
        );
    }

    /// The schema digest every `transparent_2` directory carries.
    #[test]
    fn the_schema_digest_is_golden() {
        const GOLDEN: [u8; 32] = [
            0xa3, 0xd6, 0x49, 0xee, 0x48, 0x53, 0xf9, 0x84, 0xe7, 0x6b, 0x79, 0x36, 0x04, 0xd2,
            0x5b, 0xbb, 0xea, 0xbf, 0x6d, 0xd6, 0xa0, 0x6a, 0xf3, 0x6d, 0x70, 0x55, 0x68, 0x3e,
            0xd8, 0x8a, 0x3a, 0x9e,
        ];
        let digest = SCHEMA.digest().expect("declared");
        assert_eq!(
            digest,
            SchemaDigest::new(GOLDEN),
            "{:02x?}",
            digest.as_bytes()
        );
        assert_eq!(SCHEMA.dir_name(), "transparent_2");
    }

    /// Every declaration is valid, each column's list after its count.
    #[test]
    fn every_declaration_is_valid() {
        for layout in [LAYOUT, INPUTS, OUTPUTS] {
            assert_eq!(layout.expect("declared").fixed_len(), LIST_START);
        }
    }
}
