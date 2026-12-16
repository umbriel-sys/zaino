# Changelog
All notable changes to this library will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this library adheres to Rust's notion of
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
### Changed
### Deprecated
### Removed
### Fixed

## [0.3.0] - 2026-12-16
### Added
- `render_transaction`: the verbose transaction object of `getblock` and `getrawtransaction` from a transaction's bytes, for every version (v1–v7), at a `Placement` (best chain, side chain, mempool) and with optional `Prevout`s for verbosity 3. `script_pub_key` renders a `scriptPubKey` object. For v1–v6 the result is tested equal to zebrad 7.3.0's builder.
- v5 and v6 transactions under the NU8 consensus branch decode, with Orchard and Ironwood active.
- v7 transactions (ZIP 248, with ZIP 273's PQ transparent lists) decode under the NU8 branch: value pool deltas, the coinbase bundle, PQ inputs and outputs, and the txid. `parse_block` takes a v7 coinbase's height from its coinbase bundle. New `DecodeError` variants name each v7 rejection.
- `raw::RawTransaction`: every field of a transaction of any version, proofs and signatures included, with `txid()`, `auth_digest()` (ZIP 244, ZIP 229, ZIP 248; all `0xFF` before v5) and `is_coinbase()`.
- The v7 encoder: `RawTransaction::v7`, `v7_coinbase` (from `CoinbaseAmounts`) and `encode_v7`, which refuses what the decoder would not read back.
- `accounting`: the coin an outpoint index names, the transparent delta, and the fee, stated (v7) or implied.
### Changed
- `RawTransaction::txid` and `auth_digest` return `Result<_, DigestError>`: a transaction missing a field its version encodes has no digest. `encode_v7` refuses one (`EncodeError::MissingField`) and any count past the largest CompactSize (`CompactSizeOverflow`). `RawSprout::value_balance` returns an `Option`. Decoding no longer saturates a count or sum: `DecodeError::OutOfRange` and `DecodeError::Digest`.
  _Migration:_ Propagate the digest's error. Set `lock_time` on a hand-built v7 transaction that has an input.
- The v7 decoder enforces ZIP 248's bundle-aware parsing rules 2 and 3, added to the ZIP on 2026-12-09: a `sighashInfo` of no bytes is `DecodeError::EmptySighashInfo`, and one of sighash variant 0 with associated data is `DecodeError::SighashAssociatedData`. Another variant is read as it stands.
  _Migration:_ Add arms for the two variants where `DecodeError` is matched exhaustively.
- dependency `zaino-primitives` 0.5.0→0.6.0 crossed the requirement `^0.5.0`
### Fixed
- The authorizing-data digest of a v7 transaction with transparent or PQ inputs hashes its transparent part under `ZTxAuthTransH_v7`, as ZIP 248 specifies since 2026-12-11 and zebrad 8.0.0 and Zakura 1.10.0 compute it. It used ZIP 244's `ZTxAuthTransHash`, so `RawTransaction::auth_digest` and the `authdigest` of a rendered transaction were wrong for those transactions. The vendored ZIP 248 vectors are zcash-test-vectors master `6a87933`.
### Internal
- A test holds every valid ZIP 248 vector to zebra's parse: the same domain transaction and authorizing digest.
- The renderer's comparison with zebrad's builder moved to `zaino-source-zcash-rpc`, whose parser it uses: the two crates depended on each other through a test dependency, so neither could be published first.

## [0.2.0] - 2026-12-04
### Added
- `encode_header`: a block header back to its consensus bytes, for serving headers Zaino holds.
### Changed
- **Breaking: the crate name is reused for different code.** The old `zaino-encoding` (versioned serde traits and byte helpers, removed with zainodb) is gone and none of its API remains. The crate is now the non-validating decoder from Zcash consensus bytes to the domain `Block` and `Transaction`, moved out of `zaino-source-zcash-rpc` so a crate above the source layer can decode without an adapter or a node library. `parse_block(bytes, light)`, `parse_transaction(bytes)`, `DecodeError`, `GENESIS_COINBASE_SCRIPT_SIG` (C4).
- dependency `zaino-primitives` 0.4.0→0.5.0 crossed the requirement `^0.4.0`

## [0.1.2] - 2026-10-09
### Internal
- The packaged crate carries the workspace README, whose crate-guide index now lists zaino-chain. No code change: the crate is otherwise byte-identical, and a published version cannot be reused with different content.

## [0.1.1] - 2026-09-26
### Internal
- The published package carries a README, keywords and categories.

## [0.1.0] - 2026-09-11

### Added
- New crate. Versioned encoding traits and byte helpers, moved verbatim from
  `zaino-state`'s `chain_index/types/encoding.rs`. A leaf: it knows about bytes
  and version tags, and about no domain type whatsoever.
- `ZainoVersionedSerde` — the versioned record format. Every record is a version
  tag byte followed by a version-specific body; a build writes `Self::VERSION`
  and dispatches on the tag when reading, so a newer build reads every older
  row it was taught about.
- `serialize_with_version` / `to_bytes_with_version` — reproduce the exact bytes
  a historical writer produced. Load-bearing rather than a convenience: a
  checksum computed over a nested field's *current* encoding will not verify
  against a row written with an older nested tag, so historical top-level
  encodings must pin their inner versions explicitly.
- `FixedEncodedLen` — for records whose encoded length is a constant, which is
  what lets fixed-width tables be read without a length prefix.
- `CompactSize` and the `read_*` / `write_*` primitives for `u8`…`u64`, `i64`,
  fixed byte arrays, `Option` and `Vec`, in both endiannesses.

### Changed
- No behaviour change. The traits, the helpers and the wire format are the ones
  `zaino-state` already used; the golden vectors checked in before the move pass
  unchanged after it. See ADR-0012.

### Deprecated
### Removed
### Fixed
