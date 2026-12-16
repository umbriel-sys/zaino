# `zaino-encoding` — usage

Zcash consensus bytes → Zaino's domain `Block` and `Transaction`, through a
raw layer that keeps every field; and the v7 encoder. No validator, no RPC,
no node library.

## What it does

- `parse_block(bytes, light)` — a serialized block. `light` adds the
  header's merkle root over the txids, and every anchor, note commitment and
  Orchard-shaped nullifier as a canonical field element.
- `parse_transaction(bytes)` — one serialized transaction, structure only,
  for bytes a validator has verified (a mempool transaction). Trailing bytes
  are refused.
- `encode_header(&header)` — a block header back to its consensus bytes
  (1,487 with a standard Equihash solution), the bytes its hash commits to.
- `GENESIS_COINBASE_SCRIPT_SIG` — the one coinbase without a BIP 34 height.

Malformed input is a typed `DecodeError`, never a panic.

## The raw layer

`raw::RawTransaction::parse(bytes)` reads one transaction of any version
(v1–v7) into borrowed fields, nothing dropped: scripts, JoinSplits, proofs,
signatures, and for v7 the value pool deltas, the coinbase bundle, the PQ
lists and each signature's `sighashInfo`. The domain conversion reads it, and
so does anything that must show or re-serialize a whole transaction.

```rust
use zaino_encoding::raw::RawTransaction;

let raw = RawTransaction::parse(bytes)?;
let txid = raw.txid()?;              // SHA-256d, ZIP 244, ZIP 229 or ZIP 248
let auth = raw.auth_digest()?;       // all 0xFF before v5
let coinbase = raw.is_coinbase();    // v7: by its coinbase bundle
```

Both digests are fallible (`DigestError`): a hand-built transaction missing a
field its version encodes has no digest, never one over a default. A parsed
transaction always has both.

One shape serves every version, so a field a version lacks is `None` or
empty: `lock_time` is `None` in a v7 transaction without transparent inputs;
a v7 input's `script` and a v7 bundle's `auth` are `None` when the
transaction carries no authorizing data for that bundle (a validator rejects
it; the format allows it).

## v7 (ZIP 248, with ZIP 273's PQ transparent lists)

Read under the NU8 branch only. Refused, each with its own `DecodeError`: a
bundle type no upgrade defines (`bundle_type` lists the seven) or one in a
map it may not appear in, a variant other than 0, a map out of order, a zero
value pool delta, authorizing data without effecting data, a payload not
consumed exactly, an empty bundle, a PQ output whose format and scheme are
not (`PQ_FORMAT`, `PQ_SCHEME`), a PQ input naming the null outpoint, a
`sighashInfo` of no bytes or of sighash variant 0 with associated data
(another variant is read as it stands), and a
coinbase bundle outside its encoding rules. A coinbase `blockHeight` above
`Height`'s bound is refused when converting to the domain.

A v7 transaction is a coinbase by its coinbase bundle; v5 and v6 stay
coinbases by the null outpoint, since all three versions are valid from NU8.
No rule ties a version to a height.

### Encoding

`RawTransaction::encode_v7()` writes a v7 transaction back to bytes. It
refuses whatever `parse` would not read back, so its output always decodes,
and a missing field (`EncodeError::MissingField`) or a count past the largest
CompactSize rather than writing a default.
Build one from `RawTransaction::v7(branch, expiry)` by filling the fields,
or a coinbase from the consensus amounts:

```rust
use zaino_encoding::{raw::RawTransaction, CoinbaseAmounts};

let amounts = CoinbaseAmounts { block_subsidy, lockbox_deposits, fees, nsm_contribution };
// outputs must total amounts.payout()? for the transaction to balance
let coinbase = RawTransaction::v7_coinbase(branch, height, &amounts, data, outputs, pq_outputs)?;
let bytes = coinbase.encode_v7()?;
```

`v7.deltas` is encoded as given: the caller keeps it balanced. A built
transaction's `bytes` field is empty until it is parsed.

## Rendering

`render_transaction(bytes, placement, prevouts, network)` is the verbose
transaction object of `getblock` (verbosity 2 and 3) and `getrawtransaction`,
as an adapter reading the validator holds it, for every version.

```rust
use zaino_encoding::{render_transaction, Placement};

let object = render_transaction(bytes, Placement::Mempool, None, network)?;
```

- `Placement` is the best chain (height, confirmations, block hash, time), a
  side-chain block (its hash, and its time where the caller has the block),
  or the mempool.
- `prevouts` is verbosity 3: one entry per legacy input, `None` where the
  spent output is unknown. Each known one gives its input a `prevout`; the
  fee is shown only with every one known, never for a coinbase. A v7
  transaction shows its stated fee.
- `network` encodes addresses and nothing else.

`script_pub_key(script, network)` is the `scriptPubKey` object alone.
Disassembly and script types come from `zcash_script`, as zebrad's.

For v1–v6 the result is held equal to zebrad 8.0.0's own builder, read
back by the zcash RPC adapter's parser, over zebra's block vectors and
arbitrary transactions (`zaino-source-zcash-rpc`'s
`tests/render_parity.rs`). The v7 fields (`pqvin`,
`pqvout`, `valuePoolDeltas`, `coinbase`) are held equal to the same builder
on `zaino-source-mock`'s NU8 chain (its `v7_tests`).

## Value accounting

`accounting` works on a decoded `Transaction`:

- `coin(&tx.transparent, index)` — the coin an outpoint index names, legacy
  outputs first, then PQ outputs.
- `transparent_delta(&tx, &spent)` — spent coins less outputs, both kinds.
- `fee(&tx, &spent)` — a v7 transaction's stated fee (`spent` unread), or a
  pre-v7 transaction's implied one. Not for a pre-v7 coinbase.

A v7 transaction's coinbase and NSM deltas are fields of `tx.v7`.

## What it checks, and what it does not

It enforces the structure `zcash_primitives` and `zebra-chain` check when
parsing: lengths, canonical CompactSizes, versions and version groups, known
branch ids and pool activation, reserved flag bits, value ranges, coinbase
heights; and for v7 the parsing rules of ZIP 248.

It does no curve arithmetic and checks no proof, signature or consensus
rule: the bytes come from a validator that has.

On every block zebra accepts, the result matches `zebra-chain` +
`zaino_primitives::zebra`, and the raw layer's txid and authorizing digest
are zebra's; the tests check this against zebra's block vectors and
arbitrary blocks and transactions for every upgrade, including v6. zebra is
a test oracle only. v7 is tested against the `zcash-test-vectors` whole
transactions (pinned txid and authorizing digest, byte-exact re-encoding)
and its invalid-transaction set; `src/v7_tests.rs` lists what is used and
what is held back.

## Who uses it

- `zaino-source-zcash-rpc` decodes the blocks it fetches, and adds its `Full`
  level (zebra's own parse as a cross-check) on top.
- `zaino-mempool-service` decodes each mempool transaction once at ingest.
