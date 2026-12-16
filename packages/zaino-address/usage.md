# `zaino-address` — usage

Zcash address classification, serving `validateaddress` and
`z_validateaddress`.

## Why it is its own crate

Address classification is pure parsing over `zcash_address` / `zcash_keys` /
`zcash_transparent` / `sapling-crypto`, with no chain access at all. That
dependency set is substantial and nothing else in Zaino wants it.

- Not `zaino-primitives`: every crate depends on it, so the key and Sapling
  crates classification needs would be in every crate in the workspace.
- Not `zaino-state`: address classification is domain logic, and that crate
  is the legacy stack; it would force the zcash address stack on every crate
  that merely wants its configuration types.

It isolates that dependency. Its one Zaino dependency is `zaino-primitives`,
whose `parse_zcash_address` reads the string: a string too long to be an
address is refused before any Base58 decoding.

## Use

```rust
use zaino_address::{validate_address, z_validate_address};

let result = validate_address(address_string, network);
let result = z_validate_address(address_string, network);
```

Both return domain types (`ValidatedAddress`, `ZValidatedAddress`) with **no
serde**. The served JSON, zebrad's shape, is `zainod`'s
`serve/jsonrpc/wire/address.rs`: the served schema lives in the serving layer.

A TEX address (ZIP 320) is valid for its network and is a transparent key
hash to both: `Transparent { is_script: false }` and `P2pkh`, as zebrad
classifies it.

## What is deliberately not classified

**Sprout.** `validate_address` and `z_validate_address` both report a Sprout
address as invalid, and `ZValidatedAddress` has no Sprout variant.

This is not a regression introduced by extracting the crate: the previous
implementation already fell through to `invalid()` for Sprout, with the comment
*"It could be the case that Zaino needs to support Sprout. For now, it's been
disabled."* What changed is that the *type* now says so, instead of a dead wire
variant implying support that the classifier never produced.

Zaino does not serve Sprout data anywhere else either. If that changes, add the
variant here and in `wire/address.rs` together.

## `ismine` is never emitted

the legacy full node's `ismine` field reports whether the *node's wallet* holds the key.
Zaino has no wallet, so it has no answer, and inventing `false` would be a claim
rather than an omission. `wire/address.rs` pins this with a test.

## Deprecation

`z_validateaddress` is deprecated upstream. `DEPRECATION_NOTICE` is exported for
the serving layer to log on every call; `validateaddress` is not deprecated and
carries no notice.

## Related

- [`zainod`](../zainod/usage.md) — the serving layer, where the serde impls for these types live.
