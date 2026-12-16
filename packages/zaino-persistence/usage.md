# zaino-persistence

The driven-port seam between index logic and the concrete key-value store: one
read/write interface that the sync engine (writer) and the serving layer (reader)
both depend on, implemented by backend adapters (the on-disk LSM tree, in-memory).
Index code never names a concrete store — it writes [`WriteOp`]s into a
[`Namespace`] and commits a batch atomically at a block tip, so a partially-applied
write can never be observed. Callers stay backend-agnostic at compile time; the
atomic batch commit and the commit rules hold at runtime.

## The port

- [`Backend`] — opens reader and writer handles, makes commits durable
  (`flush`), checks stored integrity (`verify`) and reports size per namespace
  (`footprint`).
- [`BackendReader`] — a snapshot: its `tip`, `get` one key, or `scan_range` a
  key range in lazily read chunks. Everything a client-serving path needs.
- [`BackendWriter`] — `commit` a batch of [`WriteOp`]s atomically at a
  [`BlockRef`](zaino_primitives::types::BlockRef) tip.
- [`MaintenanceReader`] — `scan` a whole namespace into memory, for
  maintenance, tests and tooling only. Its cost grows with the namespace, not
  the request: never use it to serve clients, where many concurrent callers
  could exhaust memory.

Keys and values are raw bytes ([`RawKey`], [`RawValue`]) that the backend stores
and returns without interpreting; the index schema owns their encoding and their
lexicographic ordering.

## Namespaces

Every namespace is declared at construction by a [`NamespaceSpec`], one of two
shapes ([`NamespaceKind`]):

- **Sequence** — records by position, each of the declared [`Width`] (fixed or
  variable). A record's key is [`sequence_key`]`(position)`, big-endian, so key
  order is position order. Append-only.
- **Map** — fixed-width keys to fixed-width values. Each key is inserted at most
  once; with `deletes`, removed at most once and never re-inserted. A map
  declared `unique` (`NamespaceSpec::unique_map`) carries the writer's promise
  that its keys are distinct by construction: the backend refuses a repeat it
  can see in its buffer, may skip the durable lookup, and reports a repeat it
  finds later (merge, scan) as `Corrupted`.

```rust,ignore
use std::num::NonZeroU32;
use zaino_persistence::{sequence_key, BackendWriter, Namespace, NamespaceSpec, Width, WriteOp};

const BLOCKS: Namespace = Namespace::new("blocks");
const BY_HASH: Namespace = Namespace::new("by_hash");
let specs = [
    NamespaceSpec::sequence(BLOCKS, Width::Variable),
    NamespaceSpec::map(BY_HASH, NonZeroU32::new(32)?, NonZeroU32::new(4)?, false),
];

let mut writer = backend.writer()?;
writer.commit(tip, vec![
    WriteOp::Put { namespace: BLOCKS, key: sequence_key(height), value: block_bytes },
    WriteOp::Put { namespace: BY_HASH, key: hash.to_vec(), value: height_bytes },
])?;
```

## Commit rules

Every backend checks every batch with [`check_commit`] before applying any of it;
a batch breaking a rule fails with that rule's [`CommitError`] and applies
nothing.

- The tip is strictly above the last committed tip (`TipNotAbove`): the store
  holds final data only, with no rollback.
- Every namespace is declared (`NamespaceNotFound`).
- Sequence: `Put` at the next position only (`NotNextPosition`), records of the
  declared width (`WidthMismatch`), no `Delete` (`DeleteNotAllowed`).
- Map: keys and values of the declared widths (`WidthMismatch`); each key once
  per batch (`DuplicateInBatch`); `Put` of an absent key (`KeyExists`; for a
  `unique` map checked against the buffer, the durable state at the backend's
  discretion); `Delete` of a present key (`KeyAbsent`) in a namespace declared
  with `deletes` (`DeleteNotAllowed`).
- Re-inserting or re-deleting a removed key is a caller error, refused with
  `KeyRemoved` while the backend still records the removal. A backend may forget
  a removal once nothing of the key is stored (the LSM tree does, after a merge).
- An empty batch is valid: it commits and advances the tip.

A backend implements [`CommitState`] (its tip, each sequence's length, each map
key's [`KeyState`]) and calls [`check_commit`]; [`check_specs`] refuses a
namespace declared twice. A backend whose key states cost reads can run the two
halves itself: [`check_shape`] (every rule needing no key state) first, then
look the keys up, then [`check_keys`]. [`is_empty_range`] says when a
`scan_range`'s bounds admit no key, so every backend ends such a scan alike.

## Visibility and durability

Each reader handle is a snapshot: every read through it, `tip` included, sees
the state as of `Backend::reader`, so its data always belongs to its tip. A
commit is visible to every reader opened after `commit` returns; a held reader
never sees it. A commit is durable after `Backend::flush`, or earlier if the
backend writes on its own (e.g. when its buffer fills). After a crash or reopen
the store holds a prefix of the commits: everything flushed, and possibly more.
A `commit` or `flush` that returns an error may still have reached the disk: after
reopening, the tip is the last acknowledged commit or the failed one.
`BackendReader::durable_tip` names the newest commit of the snapshot that
survives a crash: at or below `tip`, equal to it once `flush` has returned, and
always equal for a backend that buffers nothing.

## Point reads

`BackendReader::get` reads one key of a namespace; `get_batch` reads a batch
of keys and answers one slot per key, in order, with the same answers as one
`get` per key. A backend may serve the batch at once (sorted, prefetched, in
parallel) where that is cheaper, so prefer it wherever an index resolves many
keys per block, such as every input's prevout. A key not of the namespace's key
width (8 bytes for a sequence) fails with `ReadError::WidthMismatch` rather than
reading as absent.

`get_bytes` reads one byte range of a value: the same answer as slicing
`get`'s value, but a backend that maps its files copies only the range out,
so a field read never pays for the record around it. A range past the value's
end is `ReadError::RangeOutOfBounds`, not a shorter answer, so a read against
the wrong layout fails instead of decoding a neighbour. The default
implementation slices `get`; a backend overrides it where it can avoid the
copy. `ranged` is the shared check every backend slices through.

`with_value` hands one value's bytes to a closure and returns what it returns:
the same answer as decoding `get`'s value, without copying it out where the
backend holds it in memory. Decode in the closure and return an owned result;
don't read the backend again from inside it.

## Storage: index directories and store files

A store that keeps one directory per index touches disk only through
[`Storage`]:

- `open(dir, identity, namespaces)` creates `dir` if absent and refuses one
  stamped with another [`Identity`] (name, chain, format, schema digest) or
  other namespaces as `OpenError::Mismatch`;
- `remove(dir)` deletes a directory, refused while a backend holds it where
  the storage can tell; `children(dir)` lists the directories under `dir`;
- `lock(root)` holds the store exclusively, as its primary, until the guard
  drops;
- `read_meta(root, name)` / `write_meta(root, name, bytes)` read and replace
  a store file atomically and durably (old bytes or new, whole). The bytes
  are the caller's format;
- `open_read_only(dir, identity, namespaces)`, `primary_running(root)`,
  `write_record(lock, bytes)` / `read_record(root)`: the linked side, below.

`in_memory::InMemoryStorage` (feature `testing`) keeps all of it in maps.

## Linked: reading a store another process writes

One process, the primary, holds the store and writes it. Others link to it
read-only (D-95), and see only what the primary has made durable:

- the primary keeps a record (`write_record`, its own bytes) naming each
  index's durable tip, rewritten after each write and on each change of
  state; a reader sees the old record or the new, whole. It is not synced: a
  crash may keep an older one;
- `primary_running(root)` tells whether a primary holds the store now; it
  releases it however it ends, crash included;
- `open_read_only` returns a [`ReadOnlyBackend`]: no writer, nothing created,
  locked or removed. `refresh(durable)` moves it to the committed state whose
  tip is the announced one; readers already taken keep their snapshot.
  `Superseded` means the writer has moved past that state (refresh at its
  newer announcement), `Absent` that no index is there.

Nothing in the port polls: the caller decides when to read the record and
refresh. The conformance suite (`linked_history`, `linked_beside_a_writer`)
checks a read-only backend after every step of a history and beside a writer
on another thread.

## Overlay

[`Overlay`] holds the commits above a durable root (`None` = genesis) in memory
and reads them through `BackendReader`. `with(block, ops)` checks the commit and
returns a new overlay that shares all unchanged data with its parent, which
keeps its own version. `last_rows` is what the last block wrote, in one
allocation shared with every version that holds it. `replay` applies a block's
rows to another overlay, `rebased(root, covered)` drops those of the blocks a
new root covers, and `undone` steps back over the last block, unless it
deleted a row. A version still costs a map node per row it adds, so keep one
where you read (a chain's tip) and the rows of the blocks below it, not a
version per block.
`tip` is the last block applied, `durable_tip` the root.

Over genesis it is a complete store and enforces every commit rule. Above a
block it sees only its own writes: a key below the root reads as absent, a
sequence starts at its first append, and a delete of a key it has not seen is
taken as a key below the root. Reading through both tiers is the caller's job.

## Schema digest

[`SchemaDigest`] is 32 bytes the index layer computes over every namespace's
name, kind, widths and record layout. A backend stores it beside the name,
chain and format in the directory's identity and refuses to open a directory
written under another, so a layout change that forgot its format bump is
caught at open. The port never interprets it.

## Range scans

`BackendReader::scan_range` walks the keys of a namespace within a
[`ScanRange`] — lower and upper `Bound`s, a [`ScanDirection`], and a
`chunk_bytes` budget — and returns a lazy iterator of chunks. Each `next()`
reads one chunk. The budget bounds the bytes of the entries a chunk visits,
kept or skipped by the filter, so both memory and the work per chunk are
bounded by it (or by one oversized entry, which gets a chunk of its own), not
by the range; a consumer that stops pulling stops the reads.

The filter is called once per entry on the borrowed key and value bytes and
returns `Option<T>`: `None` skips the entry, `Some` keeps it. Decode in the
filter to avoid an intermediate copy; pass [`raw_entry`] to keep owned bytes.

```rust,ignore
use std::num::NonZeroUsize;
use std::ops::Bound;
use zaino_persistence::{raw_entry, BackendReader, ScanDirection, ScanRange};

let range = ScanRange {
    lower: Bound::Included(start_key),
    upper: Bound::Included(end_key),
    direction: ScanDirection::Reverse,
    chunk_bytes: NonZeroUsize::new(4 << 20).expect("non-zero"),
};
for chunk in reader.scan_range(ns, range, raw_entry) {
    serve(chunk?);
}
```

A chunk whose visited entries were all skipped is empty (`Some(Ok(vec![]))`);
keep pulling. The iterator ends (`None`) after the range is exhausted or after
an `Err`. Every chunk reads the reader's snapshot, and no key is returned
twice. The iterator is `Send + 'static`, so an async caller can move it into a
blocking task per chunk.

## Verification and footprint

`Backend::verify` checks that the stored bytes are exactly the bytes last made
durable, and returns a [`Verification`]: the checked commit's tip and bytes, and
one [`Unit`] per stored file (or the backend's equivalent) with its
[`Problem`]s — missing, truncated, a page or the checksum list not matching, or
harmless orphaned bytes past the commit. It checks integrity, not meaning.
`Backend::footprint` returns a [`NamespaceFootprint`] per declared namespace, in
declaration order: bytes stored and, where knowable, bytes in the page cache.
With the `serde` feature both reports derive `Serialize` (the tip as
`{ height, hash }`, the hash in display order), for a verify command's output.

## Errors

One error type per operation — [`OpenError`], [`CommitError`], [`ReadError`],
[`FlushError`], [`VerifyError`], [`FootprintError`] — each preserving the
backend's own failure as a boxed cause while naming no concrete backend type.
[`CommitError`] distinguishes each broken rule, `OutOfSpace` (the disk or quota
is full, with its cause: free space, then reopen) and `ManifestFull` (no retry
clears them on their own) and `Poisoned` (a write failed earlier: reopen).
`MergeFailed` means a background merge failed or failed to start: nothing of the
commit was applied and the backend stays usable, so retry it.
`CommitError::Corrupted` and [`ReadError::Corrupted`] mean stored bytes failed
their integrity check: stop, verify, resync (a corrupted commit also refuses
later writes). [`OpenError`] tells `Mismatch` (the store was committed under
another name, format or namespaces) and `Corrupted` (open found committed data
lost or corrupt) apart from an unavailable store. A `get` whose key is not of the namespace's key
width (8 bytes for a sequence) fails with `ReadError::WidthMismatch` rather than
reading as absent; `scan_range` bounds may be any length.

## Backends

Every backend rejects a namespace it was not constructed with: reads fail with
`ReadError::NamespaceNotFound`, and a commit naming one fails with
`CommitError::NamespaceNotFound` and applies nothing. A declared namespace with
no entries reads as empty.

Behind the `testing` feature:

- `in_memory` — a correct, IO-free backend for tests, benchmarks, and ephemeral
  runs, constructed with its specs (`InMemoryBackend::new(&specs)`); every commit
  is kept at once, and a reader is an O(1) snapshot of persistent maps.
- `conformance` — the suite every backend runs: a backend crate implements
  `conformance::Subject` once, runs `contract` as a plain test and `history`
  under proptest (`PROPTEST_CASES=1000` for a heavy run). A subject whose
  backend writes on its own says so (`Subject::writes_on_its_own`), and power
  loss is then checked to recover exactly a prefix of its commits.

The on-disk backend lives in its own adapter crate, `zaino-persistence-lsm-tree`
(see [its usage guide](../zaino-persistence-lsm-tree/usage.md)).
