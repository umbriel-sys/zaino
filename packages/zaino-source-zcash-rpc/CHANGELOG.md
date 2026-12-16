# Changelog
All notable changes to this library will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this library adheres to Rust's notion of
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.2.0] - 2026-12-16
### Added
- `ZcashRpcAdapter` implements `OneShotGetMempoolVerbose`, reading every field of `getrawmempool true`.
- Verbose transactions carry the validator's `pqvin`, `pqvout`, `valuePoolDeltas` and `coinbase`. `getaddressutxos` and `getaddressdeltas` entries under a PQ lookup address parse; a PQ coin with a non-empty script is refused.
- `getspentinfo`'s `inputList` is read: `pqvin` is a PQ spender.
- `BlockVerification::Full` checks blocks holding v7 transactions: zebra's parse must give the same block, v7 data and PQ lists included. It refused such a block.
- `getblockdeltas` entries' `pqinputs` and `pqoutputs` are read, and a verbose block's `trees` keeps which pools the validator listed.
- `getblockchaininfo` and verbose `getblock` read `nsmValueBalance`.
### Changed
- Built against zebra-chain 20 (zebrad 8.0.0).
  _Migration:_ Upgrade `zebra-chain` to 20.
- dependency `zaino-encoding` 0.2.0→0.3.0 crossed the requirement `^0.2.0`
- dependency `zaino-primitives` 0.5.0→0.6.0 crossed the requirement `^0.5.0`
- dependency `zaino-source` 0.4.0→0.5.0 crossed the requirement `^0.4.0`
### Fixed
- `get_chain_tip` reads the hash and the height from one reply (`getbestblockheightandhash`; `getblockchaininfo` on a node answering it `-32601`). The two separate calls it made could pair one block's hash with the next block's height, and cost two requests a poll.
- Under `Quirks::unchecked_address_network` a PQ lookup address for the node's network is asked of the node. Every PQ address was refused as another network's. `zainod` does not read addresses this way.
- A float in the validator's JSON is read exactly (`serde_json`'s `float_roundtrip`). `getblockchaininfo`'s `shieldedPoolFreezes` is read.
- Verbose `getblock` answering `invalid verbosity value` is `VerbosityRefused`, not a missing block. `getblockchaininfo` reads Zakura's `nsmValueBalanceZat`, and a verbosity 3 `pqvin` entry's `prevout` is read.
### Internal
- Holds `zaino-encoding`'s renderer to zebrad's own builder (`tests/render_parity.rs`).

## [0.1.0] - 2026-12-04
### Added
- `Quirks::unchecked_address_network`: the adapter refuses another network's address as `InvalidAddress` itself, reading the node's network once from `getblockchaininfo`.
- Answers `getstandardfee` by calling the validator and parsing zebrad's response; `-32601` is `GetStandardFeeError::Unsupported`.
- Raw blocks from `getblock` are parsed by zaino's own parser rather than `zebra-chain`'s deserializer: structure is checked as upstream checks it, but no curve point is decompressed, and txids are computed directly (SHA-256d to v4, ZIP 244 / ZIP 229 from v5, including v6 with Ironwood). The domain block is unchanged; about 29x faster on zebra's shielded block vectors.
- `ZcashRpcAdapter::with_block_verification(BlockVerification)`: `Light` also checks the header's merkle root and canonical field elements (~13% over the default), `Full` also requires zebra's parse to give the same block. Default `Off`, unchanged behaviour.
- The raw block parser is public: `parse_block`, `RawBlockError`, `merkle_root` and `GENESIS_COINBASE_SCRIPT_SIG`.
- The adapter reads `getblock` at verbosity 1 to 3 in full; `parse_transaction_object` reads one transaction object as the adapter does.
- `parse_block_header_object` reads a verbose `getblockheader` object exactly as the adapter does, beside `parse_transaction_object`.
### Changed
- `parse_block(bytes, verification)`: the parsed block carries no chain metadata (see `zaino-primitives`).
- Renamed from `zaino-source-zebra-rpc`, and `ZebraRpcAdapter` to `ZcashRpcAdapter`: the adapter speaks the zcash JSON-RPC interface and names no validator. What the spec leaves to the node is read through a `Quirks` table (`ZcashRpcAdapter::with_quirks`); `new` reads every reply as the spec says, so a node's result cap is a failure unless its table reads it.
- `merkle_root` is removed: use `zaino_primitives::types::MerkleRoot::of`.
- `getinfo` carries `errorstimestamp` with a healthy reply (#30); `getpeerinfo` and `gettxout` read zebrad's full shapes (#35, #36); `getnetworksolps` sends −1 for the difficulty averaging window (Q-34). New `parse_script_pub_key_object`.
- Built against zebra-chain 15 and the zebra 7.0.0 librustzcash release.
  _Migration:_ Upgrade `zebra-chain` to 15 and the `zcash_*` crates to the same versions.
- The raw block decoder moved to `zaino-encoding`. `parse_block` and `BlockVerification` are unchanged; `RawBlockError` is now `Decode` (the decoder's `DecodeError`), `Upstream` and `UpstreamMismatch` (C4).
- Built against zebra-chain 16 (zebrad 7.1.0).
  _Migration:_ Upgrade `zebra-chain` to 16.
### Fixed
- A parsed block's size is the length of the bytes it was parsed from.
- The JSON-RPC adapter answers the compact block with `getblock` verbosity 0 and 1 issued together, and refuses replies that name different blocks. The two were issued by the consumer before and never compared.
- `getchaintips` answered with −32601 is `GetChainTipsError::Unsupported`.
- Header fields are read by zebrad's rules into the header's own bytes (F2, #8, #16): the nonce and `finalsaplingroot` reversed, an all-zero root (below Sapling) absent, `blockcommitments` raw below Sapling and reversed from it, in `getblockheader`, `getblock` and `getblockdeltas`. `chainwork` is read where sent; absent or zebrad's `0` is `None` (CW-6). A `z_gettreestate` pool with no `finalState` is absent, not an empty tree (F4).
- Fields the validator always sends are required instead of defaulted when absent: `branchlen` (`getchaintips`), `solution` (`getblockheader`), `chain` and `testnet` (`getmininginfo`), `coinbase` (`gettxout`), `pruned`, `size_on_disk`, `commitments`, each pool's `monitored` and each upgrade's `name` (`getblockchaininfo`).
- zebrad 7's address-query result cap (`-8 more than {cap} … match`) is classified as `TooManyResults` on txids and utxos, rather than as an unreachable validator.
- The raw-block parser reads each JoinSplit's `vpub_old` and `vpub_new` into the transaction's Sprout value balance instead of skipping them.
- `z_getsubtreesbyindex`'s `-8` (zcashd refusing a pool it lacks) is `PoolUnavailable`, not a fault.
- The commitment-tree root ports read Sapling and Orchard roots and sizes from the verbose `getblock` reply instead of hashing every pool's frontier from `z_gettreestate`; only Ironwood, which the block reply lacks, is still hashed, and that hash now runs on the blocking pool so fetches in flight hash in parallel. A root cost about 3 ms per pool per height on the async thread, which left the chain head's window build and the store's sync CPU-bound at startup. `tokio` (`rt`) becomes a regular dependency.
### Internal
- Denies panicking code in production.
- Documentation and comments only; the examples name the right package.
