# `zaino-proto` — usage

The light-wallet protocol's generated types (`proto`), and, behind the
`zaino-primitives` feature, how domain compact blocks go onto that wire
(`compact`).

## Zaino's own services

Two services are Zaino's, not lightwalletd's; the vendored lightwalletd
files under `lightwallet-protocol/` stay identical to upstream.

| File | Service | Requests |
| --- | --- | --- |
| `proto/indexed_tip.proto` | `zaino.index.v1.IndexedTipService` | `SubscribeIndexedTips` |
| `proto/light_client.proto` | `zaino.lightclient.v1.LightClientService` | `GetBlockHeaders(BlockRange) returns (stream BlockHeader)`, `GetHistoryProof(HistoryProofRequest) returns (HistoryProof)` |

`light_client.proto` borrows `BlockRange` and `BlockID` from the lightwalletd
package; the generated code names `proto::service::{BlockRange, BlockId}`.

## The vendored protocol

`lightwallet-protocol/` is a `git subtree` of
<https://github.com/zcash/lightwallet-protocol>, last pulled at upstream tag
v0.6.0. Its three files now hold the draft of upstream pull request 39
(v0.7.0-pq.1, head `eaa9b6df`), copied over the subtree for the NU8 branch:
PQ transparent data (`CompactTx.pqVin` = 10, `pqVout` = 11,
`CompactPqTxOut`, `PoolType.PQ_TRANSPARENT` = 5, `PqOutputData`,
`GetAddressUtxosReply.pq` = 7, `LightdInfo.pqTransparentSupport` = 19 and
`pqCompactSupport` = 20). The field numbers are the draft's and may change
before an upstream release; pull the subtree again when it is tagged.
`proto/compact_formats.proto` and `proto/service.proto` are symlinks into it.
It is vendored because Zaino is a server and upstream publishes the `.proto`
files, not Rust server bindings. The generated Rust is checked in under
`src/proto/`; `build.rs` regenerates it only when `PROTOC` is set, or, with
the `heavy` feature, when `protoc` is on `PATH`.

To adopt a new upstream release:

```sh
git subtree pull --prefix=packages/zaino-proto/lightwallet-protocol \
    https://github.com/zcash/lightwallet-protocol.git <tag> --squash
```

Keep the branch linear: the subtree commit, then the regenerated files, then
the compile fixes, then the changeset recording the version adopted. Never
edit a file under `lightwallet-protocol/` by hand.

## Domain compact blocks on the wire

`compact` sits below every crate that serves compact blocks (store, chain
head, ChainView), so they can all reach it. Both directions it converts are
foreign to this crate, so it uses free functions rather than `to_wire`
methods:

```rust
use zaino_proto::compact::{compact_block_to_wire, pool_filter_from_wire, write_compact_block};

let pools = pool_filter_from_wire(&request_filter);
let block = view.compact_block(height, pools).await?;   // read under `pools`
let message = compact_block_to_wire(&block, pools);     // a prost struct
let mut frame = Vec::new();
write_compact_block(&block, pools, &mut frame);         // the same message, encoded
```

Pass the filter the block was read under. Both forms follow the same rules:

- A transaction with nothing in a requested pool is dropped. `index` keeps
  each remaining transaction's position in the block, so the coinbase stays
  `index == 0`. A nullifiers-only read's unread Sapling outputs count as
  something (`sapling_outputs_unread`), so such a transaction is served
  empty, as lightwalletd serves it. The rule is
  `PreIndexCompactTx::has_pool_data`. `whole_compact_block_to_wire` keeps
  every transaction instead: what a single-block read serves.
- `fee` is the domain fee. An unknown fee, or one over the wire's `u32`, is
  left unset (`0`), never saturated (D-60 (c)).
- A transaction's PQ inputs and outputs go out as `pqVin` and `pqVout`,
  each output with its index in the outpoint space (`pq_output_to_wire`).
  The domain filter decides whether they were read:
  `PoolTypeFilter::includes_pq_transparent` maps to
  `PoolFilter::with_pq_transparent`, a pool of its own that `TRANSPARENT`
  does not select and the default (shielded pools) leaves out.
  `prune_compact_block` treats them the same way.
- Under `PoolFilter::nullifiers_only`, tree sizes are zero, because the
  protocol's nullifier responses include none. Every other block carries its
  real sizes.

`write_compact_block` encodes straight from the domain block, with no
intermediate prost structs, and is byte-for-byte prost's encoding of
`compact_block_to_wire` (pinned by a proptest). `compact_block_len` gives its
length up front. Use the writer wherever bytes are what you want, and the
struct only where an API demands one.

`pool_filter_from_wire` goes one way only: the wire filter cannot say "no
pools", because an empty set means every shielded pool.

`proto::utils::prune_compact_block(block, &filter)` applies a wire filter to
an already-encoded `CompactBlock`: it clears the pools the filter leaves out
and drops a transaction left with nothing. Kept for consumers holding the
prost struct; reads inside zaino filter at the store.
