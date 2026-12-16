# `zaino-source-zcash-rpc` — usage

The JSON-RPC adapter: implements the `zaino-source` ports by calling a
validator over the zcash JSON-RPC interface and parsing the replies into
domain types. It names no validator: every reply is read as the spec defines
it, and what the spec leaves to the node is read through a quirk table the
caller supplies.

```rust
use zaino_source_zcash_rpc::{Quirks, ZcashRpcAdapter};

let adapter = ZcashRpcAdapter::new(rpc_client);              // spec only
let adapter = ZcashRpcAdapter::with_quirks(rpc_client, quirks); // a known node
let block = zaino_source::GetBlock::get_block(&adapter, height).await?;
```

This adapter implements **every** port that JSON-RPC can answer, so it is the
one transport that is always present. `zaino-source-zebra`'s read-state
adapter is an optional accelerator, not an alternative.

## The two halves

- `parse.rs` — `serde_json::Value` → domain types. This is Zaino's
  **external-input validation**: every field is checked, and a reply that does
  not say what it should is an error rather than a default. Fields the spec
  marks optional and some nodes omit (`chainwork`, `finalRoot`) are tolerated;
  nothing else is.
- `adapter.rs` — the port impls, and the error classification below, which is
  the part most likely to be got wrong.
- `parse_transaction_object` reads a verbose `getblock` transaction object
  exactly as the adapter does, so the mock answers through the same parser.
  A side-chain placement (`height` −1 with 0 confirmations and a `blockhash`)
  is read as no height and no confirmations; any other negative is refused.
  A v7 object's `pqvin`, `pqvout`, `valuePoolDeltas` and `coinbase` are read
  as the validators write them.
- `getaddressutxos` and `getaddressdeltas` entries may sit under a PQ lookup
  address. A PQ coin is reported with an empty script and is read as the
  lock its address names; one with a script is refused.
- `getblockdeltas` entries may carry `pqinputs` and `pqoutputs` (Zaino's
  own shape past NU8), each under a PQ lookup address.
- A verbose block's `trees` is read pool by pool: a pool left out is `None`,
  not a size of zero, so `getblock` is served with the pools the validator
  listed (zebrad leaves out an empty tree; Zakura lists Ironwood's from its
  activation, empty or not).
- `raw_block.rs` — raw block bytes → domain `Block` through
  [`zaino-encoding`](../zaino-encoding/usage.md)'s decoder, plus the `Full`
  level's cross-check against zebra's own parse.

### Block verification

`ZcashRpcAdapter::with_block_verification` sets how much more each raw block
is checked, for use against a validator you don't fully trust or while
diagnosing one:

| `BlockVerification` | Checks | Cost (zebra's shielded vectors) |
|---|---|---|
| `Off` (default) | structure only | 1× |
| `Light` | + the header's merkle root over the txids; anchors, note commitments and Orchard-shaped nullifiers as canonical field elements | ~1.13× |
| `Full` | + zebra's own parse, curve points included, which must give the same block | ~24× |

Neither level checks proofs, signatures or consensus rules. `Full` covers
v7 transactions: the linked zebra (8.0.0) parses them.

`parse_block(bytes, verification)` is public, with the three levels;
`zaino-source-mock` builds its blocks through it. A crate that only needs
to decode consensus bytes uses `zaino-encoding` directly.

### The chain tip is one reading

`get_chain_tip` reads the hash and the height from one reply, so they always
name the same block: `getbestblockheightandhash` (zebrad, Zakura; its `hash` is
the 32 bytes in internal order as a JSON array, not hex). A node that
answers it `-32601` is read through `getblockchaininfo` (`bestblockhash`,
`blocks`), and the adapter does not ask the refused method again. Any other
failure is a fetch failure, retried on the same method. JSON-RPC pushes no new
blocks, so a consumer polls this (the chain head's `poll_interval_ms`).

## Error classification: the part that matters

Every method must decide whether a validator's error reply is an *answer*
(`QueryError::Domain`) or a *failure* (`QueryError::NonDomain`). The codes are
the zcash RPC interface's (`-5`, `-8`, `-22`, `-25..=-27`, `-32601`), which
every validator serving it shares. Helpers exist so the decision is made once
per class rather than once per method:

| helper | for | maps |
|---|---|---|
| `absent_or_fetch` | height/hash-keyed reads | `-5`, `-8` → the port's "not found" |
| `invalid_address_or_fetch` | address-keyed reads | `-5` → "invalid address"; the node's result cap, if the quirk table reads one → `TooManyResults` |
| `call_parsed_optional` | `gettxout` | not-found → `Ok(None)` |
| `submission_rejection` | `sendrawtransaction` | `-22`, `-25..=-27` → the rejection reason |
| `spent_info_rejection` | `getspentinfo` | `-5` → `NotSpent`, `-32601` → `Unsupported` |
| `method_missing_or_fetch` | `getrawmempool`, `getstandardfee` | `-32601` → the port's "unavailable"/`Unsupported` |
| `pool_unavailable_or_fetch` | `z_getsubtreesbyindex` | `-8` → `PoolUnavailable` (zcashd lacks Ironwood; the pool is the only parameter it checks with `-8`) |

The remaining whole-node-state queries (`getblockchaininfo`, `getmininginfo`, …)
deliberately use plain `call_parsed`: their only domain error is "validator not
ready", which is not something the node reports with a code.

### Why reading `-8` as "absent" is safe — and where it is not

`-8` also means "your parameter was malformed", so treating it as absence would
hide a Zaino bug as a silent not-found. It is safe on the methods using
`absent_or_fetch` because **every parameter there is rendered from a domain
type**: a `Height` is always a decimal `u32`, a `BlockHash` always exactly 64
hex characters, and the verbosity arguments are literals in the file. A
malformed parameter cannot arise. One `-8` is not absence: verbose `getblock`
answering `invalid verbosity value` is `VerbosityRefused` (Zakura serves no
verbosity 3).

The address-keyed methods are the exception, and take `-5` only. There, `-8`
means the *request envelope* was wrong — a bad range, a missing field — which is
a Zaino bug and must stay a failure. The one `-8` that can be read as an answer
is a node's result cap, and only through the quirk table.

**If you add a method, state which class it is in and why.** This classification
was missing entirely at one point, and the result was that "no block at that
height" arrived as a transport fault and stalled the sync loop against a healthy
validator.

## The quirk table

`Quirks` holds the readings the spec leaves to the node, one field per
reading; `Quirks::default()` has none, so a reply the spec does not define is a
failure, never a guess. The crate that knows which node answers fills the
table: `zaino-source-zebra::rpc_adapter` builds this adapter with zebrad's
(its `-8 more than {cap} … match` result cap, and
`unchecked_address_network`: zebrad answers another network's address empty,
so the adapter refuses it as `InvalidAddress` itself, reading the node's
network once from `getblockchaininfo`). A new node-specific reading goes in
the table, not in a `match` here, so this crate's name stays true.

## Byte order at this boundary

Block hashes and txids are **byte-reversed** on the wire and internal-order in
the domain. `hash_to_display_hex` / `txid_to_display_hex` do the outbound
reversal; `parse.rs` does the inbound one. Domain values are the header's own
bytes, so the header fields follow zebrad's `get_block_header` in
`getblockheader`, `getblock` and `getblockdeltas` alike: the nonce and
`finalsaplingroot` are reversed (an all-zero root, below Sapling, is no
root); `blockcommitments` is the header's bytes below Sapling and reversed
from it. `finalorchardroot` and subtree roots are natural. `parse.rs` pins
each with a test, because getting this wrong produces valid-looking hex
naming something that does not exist.

`chainwork` is read wherever a node sends it (zcashd); absent, or zebrad's
`0` in `getblockchaininfo`, is `None`.

In `z_gettreestate` a pool with no `finalState` is not active at the block
and is absent, in the treestate and in the roots; an active pool's tree is
always sent, an empty one included.

The commitment-tree root ports read Sapling
and Orchard roots from the verbose `getblock` reply, so
both match the root a hashed `z_gettreestate` frontier yields. Only pools the
block reply lacks (Ironwood always) are hashed from the frontier, which is
what made every height cost three root computations before.

## Related

- [`zaino-source`](../zaino-source/usage.md) — the port model and the domain/fetch distinction.
- `zaino-rpc` — the transport underneath; it does no parsing.
- `zaino-source-zebra` — zebrad's quirk table, and the composite over both
  transports.
