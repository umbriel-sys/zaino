# `zaino-consensus` — usage

Zcash consensus constants, and the protocol-limit validation built on them. A
leaf crate that depends on no node implementation.

## Why the values are stated here rather than borrowed

These are protocol facts. Anything reasoning about the chain needs them,
including subsystems built to depend on as little as possible, so holding them in
a general-purpose crate meant referencing a reorg bound cost a dependency on the
config, logging and TLS stacks too.

They are also *not* any implementation's values. Zebra encodes the consensus
rules exactly as this crate does; it does not define them. Re-exporting
`zebra_chain::block::MAX_BLOCK_BYTES` would take a dependency on a peer's reading
of a specification we can read ourselves, and drag that peer's entire type system
along for a `u64`.

So each value is stated here with its provenance in the protocol specification.

## What makes that safe: the agreement tests

Independence is only safe if the two readings are checked against each other
somewhere. That somewhere is `zaino-primitives`' `zebra` module (feature
`zebra`), which owns our relationship to zebra's types. See its
`consensus_agreement` module: it asserts the constants match.

`branch_id` names each upgrade's consensus branch, and `branch_id::ORDER` and
`branch_id::rank` their activation order. A schedule may activate several
upgrades at one height (a regtest often does at height 1); the later one in
this order is in force, whatever order a validator lists them in. A branch
this crate does not know ranks after every one it does.
`zaino-primitives` depends on this crate for that order
(`NetworkUpgradeInfo::activation_order`, `branch_at`).
(The difficulty pipeline — nBits validation and work expansion — is
`CompactDifficulty` in the same crate, with its own agreement sweep in the
sibling `difficulty_agreement` module.)

A failure there does not say which side is wrong. It says the protocol moved or
one of us misread it, and that the answer needs looking up in the specification
rather than copied across. **Do not fix it by changing our value to match
zebra's** without reading the spec — that turns the test into a mirror.

`ZAKURA_TESTNET_NU8_ACTIVATION_HEIGHT` is the one value here that is an
implementation's: Zakura's public Testnet NU8 height. ZIP 280 leaves that
height to be determined and zebra compiles none, so there is no specification
value to state. Its test in the same module asserts zebra still compiles
none; when zebra gains one, replace the constant with it.

If you add a constant here, add its agreement test there in the same change.
The one exception is `MEDIAN_TIME_SPAN`: zebra-state keeps its
`POW_MEDIAN_BLOCK_SPAN` `pub(crate)`, so there is nothing public to compare;
the getblockdeltas source contract checks `mediantime` end to end instead.

## Use

```rust
use zaino_consensus::{
    validate_raw_transaction_hex, COINBASE_MATURITY, MAX_BLOCK_BYTES,
    MAX_NONFINALISED_DEPTH,
};
```

- `MAX_NONFINALISED_DEPTH` is the finalised / non-finalised seam:
  `MAX_BLOCK_REORG_HEIGHT + 1`, the `+ 1` accounting for the tip block itself.
- `FAST_TEST_MAX_NONFINALISED_DEPTH` is a tenth of it, for tests that need a
  moving seam without building a ~1001-block chain. It is a test convenience,
  never a production value: in `zaino-state` the choice between the two is
  `cfg(test)` / the `fast-test-seam` feature, and both arms derive from the
  protocol constant so neither is a literal.
- `median_time_past(times)` is protocol §7.7.3's `MedianTime` over the last
  `MEDIAN_TIME_SPAN` (11) of `times`, oldest first. A block's `mediantime`
  is it over the block's time and its ten predecessors'. Every median-time
  answer in zaino takes it from here.
- `difficulty(bits, pow_limit_bits)` is a block's difficulty as zcashd's
  `GetDifficulty` and zebrad's headers report it, against `POW_LIMIT_BITS`
  (Mainnet), `TESTNET_POW_LIMIT_BITS` or `REGTEST_POW_LIMIT_BITS`. All of these
  are checked against zebra in `zaino-primitives`' agreement tests.
- `validate_raw_transaction_hex` runs before the validator round trip, so a
  malformed or oversized submission is rejected locally. It distinguishes bad
  hex from an oversized transaction — a client that sent a truncated string
  needs to know that, not that its transaction was too big.

## Keep the dependency list where it is

`thiserror` and `hex`. Adding a node implementation here would defeat the point
of the crate; adding a general-purpose one would recreate the problem it was
extracted from.

## Related

- `packages/zaino-primitives/src/zebra.rs` — the `consensus_agreement` tests.
