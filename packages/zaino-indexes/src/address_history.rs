//! I-10 `address_history`: every receive and spend of each transparent
//! address, in chain order.
//!
//! One row per event, keyed `address hash (20) | script type (1) | height
//! (u32) | tx index (u16) | input or output index (u32) | kind`, all
//! big-endian, so an address's
//! history is one key range in chain order and the leading bytes are
//! uniformly distributed. The value is the amount. Spends are rows of their
//! own (the prevout arrives resolved in the `FoldBlock`); whether a receive
//! is still unspent is I-09's to say. Only P2PKH and P2SH outputs are
//! indexed: no address names any other script.
//!
//! PQ coins (ZIP 273) have a namespace of their own, keyed `scheme (1) |
//! commitment (32)` in place of the address. A PQ receive's index is its
//! outpoint index, which legacy and PQ outputs share; a PQ spend's is its
//! position among the transaction's PQ inputs.
//!
//! Reads stream bounded chunks; nothing materialises an address's whole
//! history.

use core::num::NonZeroUsize;
use core::ops::{Bound, RangeInclusive};

use zaino_persistence::{BackendReader, Namespace, ScanDirection, ScanRange, WriteOp};
use zaino_primitives::types::{
    BlockRef, BlockTxPosition, CoinKey, Height, PqKey, ScriptType, TransparentAddressKey,
    TransparentOutput, Zatoshis,
};

use crate::block::FoldBlock;
use crate::codec::{self, le_u64, POSITION_BYTES};
use crate::index::{check_extends, Fold, FoldError, Index};
use crate::layout::{Declared, Field, Layout, LayoutError};
use crate::schema::{NamespaceLayout, Schema};

/// The index's name: its directory and the name dependants use.
pub const NAME: &str = "address_history";

const EVENTS: Namespace = Namespace::new("address_history");
const PQ_EVENTS: Namespace = Namespace::new("address_history_pq");

/// An event's key.
pub const EVENT_KEY: Declared<Layout> = Layout::new(
    "address_event_key",
    1,
    &[
        Field::fixed("address_hash", 20),
        Field::fixed("script_type", 1),
        Field::fixed("height", 4),
        Field::fixed("tx_index", 2),
        Field::fixed("io_index", 4),
        Field::fixed("kind", 1),
    ],
);
/// An event's amount, `u64` little-endian.
pub const EVENT_VALUE: Declared<Layout> =
    Layout::new("address_event_value", 1, &[Field::fixed("value", 8)]);
/// Unique: the key carries the event's height, transaction, io index and kind.
const BY_ADDRESS: Declared<NamespaceLayout> =
    NamespaceLayout::unique_map(EVENTS, &EVENT_KEY, &EVENT_VALUE);
/// A PQ key's event: the legacy key with `scheme (1) | commitment (32)` in
/// place of the address.
pub const PQ_EVENT_KEY: Declared<Layout> = Layout::new(
    "pq_event_key",
    1,
    &[
        Field::fixed("scheme", 1),
        Field::fixed("commitment", 32),
        Field::fixed("height", 4),
        Field::fixed("tx_index", 2),
        Field::fixed("io_index", 4),
        Field::fixed("kind", 1),
    ],
);
const BY_PQ_KEY: Declared<NamespaceLayout> =
    NamespaceLayout::unique_map(PQ_EVENTS, &PQ_EVENT_KEY, &EVENT_VALUE);
/// Bytes naming an address: hash then script type.
const ADDRESS_BYTES: usize = 21;
/// Bytes naming a PQ key: scheme then commitment.
const PQ_KEY_BYTES: usize = 33;
/// Bytes of a key after what names the coins: position, io index, kind.
const EVENT_BYTES: usize = 11;

/// The schema: a map of events per kind of coin.
pub const SCHEMA: Schema = Schema::new(NAME, 2, &[BY_ADDRESS, BY_PQ_KEY]);

/// Whether an event paid the address or spent from it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventKind {
    /// Output `index` of the transaction paid the address.
    Received,
    /// Input `index` of the transaction spent one of its outputs.
    Spent,
}

/// One receive or spend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AddressEvent {
    /// The transaction.
    pub position: BlockTxPosition,
    /// Received: the output's index in the transaction's outpoint space,
    /// which legacy and PQ outputs share. Spent: the input's position in its
    /// own list (a PQ key's spends are PQ inputs).
    pub index: u32,
    /// Received or spent.
    pub kind: EventKind,
    /// The amount.
    pub value: Zatoshis,
}

/// I-10.
pub struct AddressHistory;

/// The last stored block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    /// The last stored block.
    pub tip: BlockRef,
}

impl Index for AddressHistory {
    const SCHEMA: Schema = SCHEMA;
    // Serving joins the txid at each event's position and, for a spend, the
    // input's prevout; spent status is the caller's join with I-09.
    const READS: &'static [&'static str] = &[crate::txids::NAME, crate::transparent::NAME];
    const BUILDS_FROM: &'static [&'static str] =
        &[crate::txid_location::NAME, crate::transparent::NAME];
    type State = State;

    fn resume<R: BackendReader>(backend: &R) -> Result<Option<State>, FoldError> {
        Ok(backend.tip()?.map(|tip| State { tip }))
    }

    fn fold(state: Option<&State>, block: &FoldBlock) -> Result<Fold<State>, FoldError> {
        check_extends(NAME, state.map(|state| state.tip), block)?;
        let reference = block.reference();
        let mut ops = Vec::new();
        // Consensus: the genesis coinbase's outputs can never be spent, and
        // no address index holds them.
        let txs = match crate::block::is_genesis(block) {
            true => &[][..],
            false => block.transactions(),
        };
        for (tx_index, tx) in (0u32..).zip(txs) {
            let position = BlockTxPosition::new(reference.height, tx_index);
            let received = (0u32..).zip(&tx.compact().transparent_outputs);
            let spent = (0u32..).zip(tx.resolved_prevouts(NAME)?);
            let events = received
                .map(|(index, output)| (index, EventKind::Received, output))
                .chain(spent.map(|(index, prevout)| (index, EventKind::Spent, prevout)));
            for (index, kind, output) in events {
                if let Some(address) = address_of(output) {
                    ops.push(WriteOp::Put {
                        namespace: EVENTS,
                        key: event_key(&address_bytes(address), position, index, kind)?,
                        value: u64::from(output.value).to_le_bytes().to_vec(),
                    });
                }
            }
            // a PQ receive is at its shared output index; a PQ spend at its
            // position among the PQ inputs
            let received = tx.compact().pq_outputs.iter();
            let spent = (0u32..).zip(tx.resolved_pq_prevouts(NAME)?);
            let events = received
                .map(|pq| (pq.index, EventKind::Received, &pq.output))
                .chain(spent.map(|(index, prevout)| (index, EventKind::Spent, prevout)));
            for (index, kind, output) in events {
                ops.push(WriteOp::Put {
                    namespace: PQ_EVENTS,
                    key: event_key(&pq_key_bytes(output.lock.key()), position, index, kind)?,
                    value: u64::from(output.value).to_le_bytes().to_vec(),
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

    /// The events of `coins` (an address, or a PQ key) at `heights`, in
    /// chain order, as lazily read chunks of at most about `chunk_bytes`
    /// each.
    pub fn events(
        &self,
        coins: CoinKey,
        heights: RangeInclusive<Height>,
        chunk_bytes: NonZeroUsize,
    ) -> impl Iterator<Item = Result<Vec<AddressEvent>, FoldError>> + Send + 'static + use<'a, R>
    {
        let (namespace, prefix) = match coins {
            CoinKey::Legacy(address) => (EVENTS, address_bytes(address).to_vec()),
            CoinKey::Pq(key) => (PQ_EVENTS, pq_key_bytes(key).to_vec()),
        };
        let at = |height: u32| {
            let mut key = prefix.clone();
            key.extend_from_slice(&height.to_be_bytes());
            key
        };
        let upper = match u32::from(*heights.end()).checked_add(1) {
            Some(next) => Bound::Excluded(at(next)),
            None => Bound::Included(at(u32::from(*heights.end()))),
        };
        let range = ScanRange {
            lower: Bound::Included(at(u32::from(*heights.start()))),
            upper,
            direction: ScanDirection::Forward,
            chunk_bytes,
        };
        let named = prefix.len();
        self.backend
            .scan_range(namespace, range, move |key, value| {
                Some(event(named, key, value))
            })
            .map(|chunk| chunk?.into_iter().collect::<Result<Vec<_>, _>>())
    }
}

/// An output's address, for the two scripts an address can name.
fn address_of(output: &TransparentOutput) -> Option<TransparentAddressKey> {
    TransparentAddressKey::from_standard_script(output.script.as_bytes())
}

fn address_bytes(address: TransparentAddressKey) -> [u8; ADDRESS_BYTES] {
    let mut out = [0; ADDRESS_BYTES];
    let (hash, kind) = out.split_at_mut(20);
    hash.copy_from_slice(&address.hash);
    kind.copy_from_slice(&[script_type_byte(address.script_type)]);
    out
}

fn script_type_byte(script_type: ScriptType) -> u8 {
    match script_type {
        ScriptType::P2PKH => 0,
        ScriptType::P2SH => 1,
        ScriptType::NonStandard => 2,
    }
}

fn pq_key_bytes(key: PqKey) -> [u8; PQ_KEY_BYTES] {
    let mut out = [0; PQ_KEY_BYTES];
    let (scheme, commitment) = out.split_at_mut(1);
    scheme.copy_from_slice(&[key.scheme]);
    commitment.copy_from_slice(&key.commitment);
    out
}

/// An event's key: what names the coins, then where and what the event is.
fn event_key(
    named: &[u8],
    position: BlockTxPosition,
    index: u32,
    kind: EventKind,
) -> Result<Vec<u8>, LayoutError> {
    let mut out = named.to_vec();
    out.extend_from_slice(&codec::position_bytes(position)?);
    out.extend_from_slice(&index.to_be_bytes());
    out.push(match kind {
        EventKind::Received => 0,
        EventKind::Spent => 1,
    });
    Ok(out)
}

/// The event of a key whose first `named` bytes name its coins.
fn event(named: usize, key: &[u8], value: &[u8]) -> Result<AddressEvent, FoldError> {
    let rest = key.get(named..).ok_or(LayoutError::Truncated {
        field: "address_event_key",
        needed: named,
        len: key.len(),
    })?;
    let rest = codec::array::<EVENT_BYTES>(rest, "address_event_key")?;
    let (at, rest) = rest.split_at(POSITION_BYTES);
    let (io, kind) = rest.split_at(4);
    let kind = match kind {
        [0] => EventKind::Received,
        [1] => EventKind::Spent,
        _ => return Err(FoldError::continuity(NAME, "unknown event kind")),
    };
    let amount = le_u64(value, "value")?;
    Ok(AddressEvent {
        position: codec::position(NAME, at)?,
        index: codec::array::<4>(io, "io_index").map(u32::from_be_bytes)?,
        kind,
        value: Zatoshis::new(amount)
            .map_err(|_| FoldError::continuity(NAME, format!("stored value {amount}")))?,
    })
}

#[cfg(test)]
mod tests {
    use zaino_persistence::{Backend as _, SchemaDigest};
    use zaino_primitives::types::{PoolBalances, Script, TransactionId, TransparentInput};

    use super::*;
    use crate::block::FoldTx;
    use crate::testing::{backend, block_with, fold_all, tx};

    fn p2pkh(hash: u8) -> Script {
        let mut script = vec![0x76, 0xa9, 0x14];
        script.extend_from_slice(&[hash; 20]);
        script.extend_from_slice(&[0x88, 0xac]);
        Script::from(script)
    }

    fn pay(hash: u8, value: u64) -> TransparentOutput {
        TransparentOutput {
            value: Zatoshis::new(value).expect("in range"),
            script: p2pkh(hash),
        }
    }

    fn with(n: u32, spends: Vec<TransparentOutput>, outputs: Vec<TransparentOutput>) -> FoldTx {
        let mut compact = tx(n).compact().clone();
        compact.transparent_inputs = spends
            .iter()
            .map(|_| TransparentInput {
                prev_txid: TransactionId::from([9; 32]),
                prev_index: 0,
            })
            .collect();
        compact.transparent_outputs = outputs;
        FoldTx::try_new(compact, PoolBalances::default(), Some(spends)).expect("paired")
    }

    fn key_of(hash: u8) -> TransparentAddressKey {
        TransparentAddressKey::from_script(p2pkh(hash).as_bytes())
    }

    fn all(
        reader: &Reader<'_, impl BackendReader>,
        hash: u8,
        heights: RangeInclusive<u32>,
    ) -> Vec<AddressEvent> {
        let heights = Height::try_from(*heights.start()).expect("h")
            ..=Height::try_from(*heights.end()).expect("h");
        reader
            .events(CoinKey::Legacy(key_of(hash)), heights, NonZeroUsize::MIN)
            .collect::<Result<Vec<_>, _>>()
            .expect("scan")
            .concat()
    }

    /// Receives and spends read back per address in chain order, bounded
    /// by height; other addresses, non-standard scripts and the genesis
    /// coinbase's outputs do not appear.
    #[test]
    fn events_stream_per_address_in_chain_order() {
        let odd = TransparentOutput {
            value: Zatoshis::new(3).expect("3"),
            script: Script::from(vec![0x6a, 1, 2]),
        };
        // A raw 21-byte script tagged like zainodb's legacy rows names no
        // address, so it must not land under address 1.
        let mut tagged = vec![0x00];
        tagged.extend_from_slice(&[1; 20]);
        let legacy_form = TransparentOutput {
            value: Zatoshis::new(4).expect("4"),
            script: Script::from(tagged),
        };
        let chain = [
            block_with(0, vec![with(0, vec![], vec![pay(1, 99)])]),
            block_with(1, vec![with(1, vec![], vec![pay(1, 50), pay(2, 7)])]),
            block_with(
                2,
                vec![
                    tx(2),
                    with(
                        3,
                        vec![pay(1, 50)],
                        vec![pay(1, 20), odd, pay(2, 30), legacy_form],
                    ),
                ],
            ),
        ];
        let backend = backend(&SCHEMA);
        fold_all::<AddressHistory>(&backend, &chain).expect("folded");
        let reader = backend.reader().expect("reader");
        let reader = Reader::new(&reader);
        let at = |height: u32, tx_index| {
            BlockTxPosition::new(Height::try_from(height).expect("h"), tx_index)
        };
        let ev = |position, index, kind, value| AddressEvent {
            position,
            index,
            kind,
            value: Zatoshis::new(value).expect("v"),
        };
        assert_eq!(
            all(&reader, 1, 0..=2),
            vec![
                ev(at(1, 0), 0, EventKind::Received, 50),
                ev(at(2, 1), 0, EventKind::Received, 20),
                ev(at(2, 1), 0, EventKind::Spent, 50),
            ]
        );
        assert!(all(&reader, 1, 0..=0).is_empty(), "genesis outputs");
        assert_eq!(all(&reader, 1, 2..=2).len(), 2, "height-bounded");
        assert_eq!(
            all(&reader, 2, 0..=2),
            vec![
                ev(at(1, 0), 1, EventKind::Received, 7),
                ev(at(2, 1), 2, EventKind::Received, 30),
            ]
        );
        assert!(all(&reader, 3, 0..=2).is_empty());
    }

    /// The schema digest every `address_history_2` directory carries.
    #[test]
    fn the_schema_digest_is_golden() {
        const GOLDEN: [u8; 32] = [
            0x10, 0x3b, 0x56, 0x15, 0xab, 0x4f, 0xc3, 0xb0, 0xae, 0x54, 0x94, 0x0e, 0x23, 0x6f,
            0x7c, 0x38, 0x8f, 0xdd, 0x2c, 0xd5, 0xd0, 0x06, 0x11, 0xb3, 0x25, 0xdc, 0x1e, 0xf0,
            0x8e, 0xb1, 0xb4, 0xf6,
        ];
        let digest = SCHEMA.digest().expect("declared");
        assert_eq!(
            digest,
            SchemaDigest::new(GOLDEN),
            "{:02x?}",
            digest.as_bytes()
        );
        assert_eq!(SCHEMA.dir_name(), "address_history_2");
    }

    /// Every declaration is valid, the key at the width `event_key` writes.
    #[test]
    fn every_declaration_is_valid() {
        assert_eq!(
            EVENT_KEY.expect("declared").fixed_len(),
            ADDRESS_BYTES + EVENT_BYTES
        );
        assert_eq!(
            PQ_EVENT_KEY.expect("declared").fixed_len(),
            PQ_KEY_BYTES + EVENT_BYTES
        );
        assert_eq!(EVENT_VALUE.expect("declared").fixed_len(), 8);
        BY_ADDRESS.expect("declared");
        BY_PQ_KEY.expect("declared");
    }

    /// A PQ key's history is its own: a receive at the shared output index,
    /// a spend at its position among the PQ inputs, apart from any address.
    #[test]
    fn a_pq_key_has_its_own_history() {
        use zaino_primitives::types::{CompactPqOutput, PqLock, PqOutput, TransparentCoin};
        let coin = |commitment: u8, value: u64| PqOutput {
            value: Zatoshis::new(value).expect("in range"),
            lock: PqLock {
                format: 0,
                scheme: 1,
                commitment: [commitment; 32],
            },
        };
        // one legacy output, then a PQ output at index 1
        let mut funding = with(1, Vec::new(), vec![pay(4, 10)]).compact().clone();
        funding.pq_outputs = vec![CompactPqOutput {
            index: 1,
            output: coin(9, 70),
        }];
        let funding =
            FoldTx::try_new(funding, PoolBalances::default(), Some(Vec::new())).expect("paired");
        // a legacy input, then a PQ input spending the coin
        let mut spending = with(2, vec![pay(4, 10)], Vec::new()).compact().clone();
        spending.pq_inputs = vec![TransparentInput {
            prev_txid: funding.compact().txid,
            prev_index: 1,
        }];
        let spending = FoldTx::try_new(spending, PoolBalances::default(), None)
            .expect("unresolved")
            .with_coins(vec![
                TransparentCoin::Legacy(pay(4, 10)),
                TransparentCoin::Pq(coin(9, 70)),
            ])
            .expect("paired");
        let chain = [
            block_with(0, vec![tx(0)]),
            block_with(1, vec![tx(10), funding]),
            block_with(2, vec![tx(20), spending]),
        ];
        let backend = backend(&SCHEMA);
        fold_all::<AddressHistory>(&backend, &chain).expect("folded");
        let reader = backend.reader().expect("reader");
        let reader = Reader::new(&reader);
        let heights = Height::try_from(0).expect("h")..=Height::try_from(9).expect("h");
        let events = |key: CoinKey| {
            reader
                .events(key, heights.clone(), NonZeroUsize::MIN)
                .collect::<Result<Vec<_>, _>>()
                .expect("scan")
                .concat()
        };
        let pq = events(CoinKey::Pq(coin(9, 70).lock.key()));
        let seen: Vec<(u32, u32, EventKind, u64)> = pq
            .iter()
            .map(|event| {
                (
                    u32::from(event.position.height),
                    event.index,
                    event.kind,
                    u64::from(event.value),
                )
            })
            .collect();
        assert_eq!(
            seen,
            [
                (1, 1, EventKind::Received, 70),
                (2, 0, EventKind::Spent, 70)
            ]
        );
        assert!(events(CoinKey::Pq(coin(8, 70).lock.key())).is_empty());
        assert_eq!(events(CoinKey::Legacy(key_of(4))).len(), 2);
    }
}
