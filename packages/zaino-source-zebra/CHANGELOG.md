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

## [0.4.0] - 2026-12-16
### Added
- A connected zebra source pushes new blocks: `subscribe_to_blocks_received` wakes on each tip change of the read-state syncer, so the chain head, and the mempool through it, follow a block within milliseconds instead of on the head's 1-second poll.
- `ZebraValidator` implements `OneShotGetMempoolVerbose`, over JSON-RPC as its other mempool ports are.
- The read-state adapter reads NU8 chains. `ZebraValidator::connect` no longer refuses a schedule that includes NU8. The address ports take PQ lookup strings beside legacy addresses and answer as zebrad's address methods do (both indexes at one best chain tip, merged in chain order); `get_block_deltas` lists PQ inputs and outputs; the pool list carries `fdldf`.
- `verify_network` verifies a validator's schedule without constructing a zebra network, and checks a `ConfiguredTestnet`. On the public testnet an NU8 height is checked against the one zebra compiles (ZIP 280's, 4,726,000).
- The read-state `getblockchaininfo` reports the NSM value balance as zebrad does: the stored balance plus the ZIP 237 seed credited at NU7 - 1, monitored from NU7 - 1.
### Changed
- `ZebraValidator::connect` refuses the `ConfiguredTestnet` kind, with an error naming the JSON-RPC backend. `adopt_network` refuses `ConfiguredTestnet`, which has no zebra network.
  _Migration:_ Use the JSON-RPC backend for a configured testnet. Call `verify_network` where only the check is needed.
- Built on zebra-chain 20, zebra-state 22 and zebra-rpc 25: the read-state adapter opens state format 30 (`state/v30/<network>`). The NU8 heights of Mainnet and the public Testnet are the ones zebra compiles.
  _Migration:_ Run zebrad 8.0.0 or later, once, before connecting.
- dependency `zaino-primitives` 0.5.0→0.6.0 crossed the requirement `^0.5.0`
- dependency `zaino-source` 0.4.0→0.5.0 crossed the requirement `^0.4.0`
- dependency `zaino-source-zcash-rpc` 0.1.0→0.2.0 crossed the requirement `^0.1.0`
### Internal
- The read state names no shielded pool freezes: they are zebrad's configuration. `ZebraValidator` answers `getblockchaininfo` over JSON-RPC.

## [0.3.0] - 2026-12-04
### Added
- Routes `getstandardfee` to the JSON-RPC transport in both deployment modes, as `getblocksubsidy` is.
- `ZebraValidator::connect` builds the source from plain settings (an RPC client config, the network kind, `ReadStateSettings`), so a caller names no zebra type. `adopt_network` and `AdoptError` (moved from zaino-state).
### Changed
- Absorbs `zaino-source-zebra-readstate`: `ZebraReadStateAdapter` and the `tracing` and `test_dependencies` features are this crate's. `rpc_adapter` builds the zcash RPC adapter with zebrad's quirk table (its `-8 more than {cap} … match` result cap), the one place that table lives. `ZebraValidator` takes a `ZcashRpcAdapter`.
- Built against zebra-chain 15 and zebra-state 16 (zebrad 7.0.0): opens the v29 state format, so the primary zebrad must be 7.0.0 and already migrated.
  _Migration:_ Upgrade `zebra-chain` to 15 and `zebra-state` to 16. Run zebrad 7.0.0 once before pointing the adapter at its state directory.
- The temp directory zebra's read-only state leaves behind (`zebra-secondary_state-…`) is removed when the read-state adapter drops. `ZebraReadStateAdapter::from_service` takes the `SecondaryStateDirs` an `Opening` around the launch returns; `open` tracks its own.
- Built against zebra-chain 16, zebra-state 17 and zebra-rpc 20 (zebrad 7.1.0): still the v29 state format, so the primary zebrad must be 7.1.0.
  _Migration:_ Upgrade `zebra-chain` to 16 and `zebra-state` to 17. Run zebrad 7.1.0 as the primary.
- `Opening` and `SecondaryStateDirs` are removed and `ZebraReadStateAdapter::from_service` no longer takes the secondary directories: zebra-state 17 removes its own `zebra-secondary_state-…` temp directory when the database drops.
  _Migration:_ Drop the `Opening` around the launch and the fourth argument to `from_service`.
- zebra's state syncer is watched. If it ends before the state is synced, `ZebraValidator::connect` starts it again for five minutes (waits of 5 seconds doubling to 60), then fails with the new `ConnectError::SyncerKeepsEnding`: how often it ended, why (its panic message) and what to check. An ended syncer is reported through `SourceLifecycle::failure()` with why it ended. The syncer is stopped when the adapter drops and when a `connect` fails. `ZebraReadStateAdapter::from_service` takes the syncer's `JoinHandle<()>`, not an `Arc` of it. `ConnectError` also gains `SyncerEnded`.
  _Migration:_ Pass `Some(handle)` to `from_service` in place of `Some(Arc::new(handle))`. An exhaustive match on `ConnectError` handles `SyncerEnded` and `SyncerKeepsEnding`.
- dependency `zaino-primitives` 0.4.0→0.5.0 crossed the requirement `^0.4.0`
- dependency `zaino-rpc` 0.4.0→0.5.0 crossed the requirement `^0.4.0`
- dependency `zaino-source` 0.3.0→0.4.0 crossed the requirement `^0.3.0`
- dependency `zaino-source-zcash-rpc` is first released, at 0.1.0
### Fixed
- An address for another network is `InvalidAddress` on every address port, through read-state and through the RPC adapter, as zcashd answers it. zebrad answered such queries empty.
- `get_block` / `get_block_by_hash` no longer answer a zeroed `chain_metadata`; the block type has none.
- The zebra source answers `get_blockchain_info` over JSON-RPC. Read from the read-only state, the lockbox pool and the chain supply stopped at the finalised tip's values: zebra's syncer commits non-finalised blocks without their deferred (lockbox) amounts.
- With the `tracing` feature, `ZebraValidator::connect` logs each step it takes, how long opening zebra's state took, and both heights while the state is behind the validator's tip (every 10 seconds, not every second).
- The read-state adapter answers the compact block whole from zebra's state: the block and its three tree counts, read by that block's own hash. A block range passed to zebrad made one JSON-RPC `getblock` call per block for the tree sizes; it now makes none.
- `get_chain_tips` answers `Unsupported` without a round trip: zebrad has no `getchaintips`.
- The read-state `getblockdeltas` states no chainwork: zebra tracks none.
- The read-state `getblockchaininfo` reports `verificationprogress` 1.0 on regtest and asks the tip difficulty as zebrad's own does (#54).
- `ZebraValidator::connect` no longer waits without end: it fails when zebra serves no tip within five minutes, when the state syncer stops, or when the state sits behind zebra's tip for five minutes without advancing. A syncer that stops later is reported through `SourceLifecycle::failure()`. Every read of zebra's state has a 120-second timeout (`ReadStateError::TimedOut`).
- Address txids, utxos and deltas enforce zebrad 7's 100,000-row cap (`TooManyResults`) instead of answering without bound, and TEX addresses are refused rather than answered empty.
- The read-state adapter's `getaddressdeltas` reports spends as well as receives: each input's funding output is resolved and, where it paid a requested address, debited under the input's index, as zcashd documents. Zebra has no `getaddressdeltas`, so this is the only answer a zebrad-backed deployment has, and it previously omitted every debit.
- The read-state adapter keeps the source contract the RPC adapter keeps: `get_commitment_tree_roots` answers a side-chain block's roots (any-chain reads) and refuses an unknown hash as `BlockNotFound` rather than empty roots; an invalid or TEX address is the port's `InvalidAddress` rather than a fault.
- The read-state adapter answers no tree root for a pool whose upgrade is not active at the block (D-68: absent before activation, never an empty tree), the gate its treestate already applied. The store's chain-metadata index recorded the seeded empty trees as size 0, so `pool_frontier` answered `Empty` below Sapling, NU5 and NU6.3 where the validator answers absent.
- Read-state treestates keep the source contract: by hash, a side-chain block's treestate is answered (any-chain reads; best-chain blocks still read only their header) and an unknown hash is `BlockNotFound`; by height, a height past the tip is `HeightNotFound`. Both were faults before.
- The read-state adapter answers no treestate for a pool whose upgrade is not active at the block, the gate zebra's `z_gettreestate` applies. Zebra's state seeds every tree at genesis, so the state backend served an encoded empty tree below activation where the fetch backend served nothing, and `GetTreeState` differed by transport.
- The read-state `getblockdeltas` difficulty is zcashd's `GetDifficulty` (as zebrad reports a header's), not the 128-bit ratio, which differed in the eighth digit.
- The read-state adapter's `InvalidData` and `OffContract` faults map to `FailureMode::InvalidSourceData` instead of `Parse`.
- The read-state adapter implements the verbose block header, and the zebra source reads it from the state first, falling back to JSON-RPC for a block the state has not replayed or that is off the best chain. It was sent to JSON-RPC only. The answer is assembled from the state requests and rules of zebrad's own `getblockheader` handler, as zebrad's response object, and read back as the JSON-RPC adapter reads zebrad's reply. The verbose block stays on JSON-RPC: the read-only state lacks the lockbox pool's amounts for non-finalised blocks.
- `GetBlock` and `GetRawBlock` by height fall back to JSON-RPC on a read-state miss. zebra-state 17's read-only state answers "no block" until it has replayed a new block's whole body, where zebra-state 16 returned the block with its transaction list truncated.
### Internal
- The read-state `getblockdeltas` takes its `mediantime` from `zaino_consensus::median_time_past` instead of its own copy.
- Denies panicking code in production: the median block time of no blocks is an error, and the next block hash at the maximum height is none. Arithmetic is checked or saturating.
- Documentation only.

## [0.2.3] - 2026-10-09
### Changed
- dependency `zaino-primitives` 0.3.0→0.4.0 crossed the requirement `^0.3.0`
- dependency `zaino-source` 0.2.2→0.3.0 crossed the requirement `^0.2.2`
### Internal
- The composite validator implements `ValidatorSource` and normalises its read-state fast-path faults to the seam; adapt to the renamed seam error.

## [0.2.2] - 2026-09-26
### Changed
- dependency `zaino-primitives` 0.2.1→0.3.0 crossed the requirement `^0.2.1`

## [0.2.1] - 2026-09-11

### Added
### Changed
- Documentation no longer refers to zcashd, whose support was removed from
  Zaino. No code change.
### Deprecated
### Removed
### Fixed

## [0.2.0] - 2026-08-28

### Added
### Changed
- `ZebraValidator` implements `zaino-source` 0.2.0's renamed single-attempt
  ports (`OneShotGetBlock` and peers); routing behaviour is unchanged.
### Deprecated
### Removed
### Fixed

## [0.1.0] - 2026-08-14

### Added
- New crate. `ZebraValidator` — the composite holding both Zebra adapters and
  implementing every `zaino-source` port by routing each question to whichever
  transport can answer it.
- Constructors `rpc_only`, `spawn_rpc` and `spawn_direct`, replacing the
  `ValidatorConnector` enum's construction paths.
- Routing for the three mempool sourcing ports (`GetMempoolMetadata`,
  `GetRawMempoolTransaction`, `GetMempoolSourceTip`), all pinned to JSON-RPC.
  `GetMempoolSourceTip` in particular does *not* use `fast_or_slow!`, unlike its
  `GetChainTip` neighbour: it tags a mempool set read over JSON-RPC, and a tip
  read from the state database would differ by a block for reasons unrelated to
  the mempool, which a consumer would misread as a real tip change.

### Changed
- **`Fetch`-only and `State` are now configurations of one type, not variants
  of an enum.** The composite always holds an RPC adapter and optionally a
  read-state adapter. The old 3,145-line enum matched in every method to answer
  two unrelated questions at once — *can* this transport serve the query, and
  *should* it when both can. Capability is now structural (an adapter that
  cannot answer a question does not implement its port) and preference is a
  routing table.
- Three routing rules, applied per port: read-state where available
  (`fast_or_slow`); read-state first with an RPC fallback on a retryable miss
  (`fast_then_slow`, which preserves `GetBlockByHash`'s side-chain behaviour,
  previously an undocumented per-variant difference); or RPC only.
- `getblockdeltas` and `getaddressdeltas` route to read-state **first**,
  inverting the usual preference, because zebrad does not implement either
  method. On an RPC-only deployment against zebrad they have no answer at all.

### Deprecated
### Removed
### Fixed
