# Changelog
All notable changes to this binary and library (`zainodlib`) will be
documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this crate adheres to Rust's notion of
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
### Changed
### Deprecated
### Removed
### Fixed

## [0.12.0] - 2026-12-16
### Added
- `[chain_head] poll_interval_ms` sets how often the validator's tip is polled (default 1000, zero refused). The `zebra` kind now pushes each block as it arrives, and the poll stays as a backup; `zcash_rpc` follows by the poll alone.
- `getrawmempool true` is served: the validator's verbose listing of its own mempool, in zebrad's fields. Without `verbose` the txids are Zaino's own mempool's, as before; the two can differ for a moment.
- `getaddressutxos` writes an empty `script` for a PQ coin.
- `getspentinfo` answers `inputList: "pqvin"` where a PQ input spent the output.
- `validator.kind = "zebra"` serves an NU8 chain from zebrad's state: v7 transactions, PQ coins and PQ lookup addresses, as the `zcash_rpc` kind does. It refused any schedule that includes NU8.
- `getblockchaininfo` carries `shieldedPoolFreezes` where the validator reports it: the shielded pools zebrad 8.0.0 is set to freeze, and from what height.
- `network = "ConfiguredTestnet"`: a test network that shares the public testnet's genesis and addresses but has its own activation schedule, taken from the validator. It needs `validator.kind = "zcash_rpc"` and keeps its own store directory (`configured-testnet`).
- The NU8 consensus branch (`42e13092`) is known. On the public testnet NU8 is verified at ZIP 280's height, 4,726,000.
- A chain past NU8 is served. Every transparent address method, on JSON-RPC and gRPC, takes PQ lookup addresses (ZIP 273) beside legacy ones. Verbose transactions carry `pqvin`, `pqvout`, `valuePoolDeltas` and the v7 coinbase bundle; `getblockdeltas` has `pqinputs` and `pqoutputs`; `z_validateaddress` answers a PQ lookup address as a valid unified address. gRPC follows lightwallet-protocol v0.7.0: `pqTransparentSupport` and `pqCompactSupport` are true, `GetBlock` carries `pqVin` and `pqVout`, `GetBlockRange` and `GetMempoolTx` carry them when `PQ_TRANSPARENT` is named, and `GetAddressUtxos` answers a PQ coin with `pq` set. See `docs/rpc_api.md`.
- `getblockchaininfo` and verbose `getblock` serve the validator's `nsmValueBalance` (zebrad 7.2.0 and later); it is absent when the validator reports none.
### Changed
- `serve::backend::ServeInfo` no longer has `validator_build` and `validator_subversion`.
  _Migration:_ Drop both fields where a `ServeInfo` is built. Read the validator's current build and subversion with `zaino-service`'s `node_info`.
- `BlockchainInfoWire::from_domain` returns `Self`; `UnknownValuePool` is removed.
  _Migration:_ Drop the error handling at the call site.
- Built on the zebrad 8.0.0 crates (zebra-chain 20, zebra-state 22, zebra-rpc 25) and the librustzcash releases they link (`zcash_primitives` 0.32, `zcash_address` 0.15, `zcash_protocol` 0.12, `zcash_transparent` 0.13, `zcash_keys` 0.18, `zcash_script` 0.7, `orchard` 0.17, `sapling-crypto` 0.10). Mainnet's NU8 height, 3,685,000, is known: a build without it refuses to start on a validator that reports it. The oldest supported zebrad is 8.0.0. With `validator.kind = "zebra"` Zaino reads zebrad's state database in format 30, which zebrad 7 does not write. Address checks follow `zcash_address` 0.15: an all-uppercase Bech32 or Bech32m address is read as its lowercase form, and one with invalid padding is refused.
  _Migration:_ Upgrade zebrad to 8.0.0 or later before this zainod. With `validator.kind = "zebra"`, let zebrad run once first so its state is upgraded from `state/v29` to `state/v30`; the upgrade is one way.
- dependency `zaino-chain` 0.3.0→0.4.0 crossed the requirement `^0.3.0`
- dependency `zaino-chain-head` 0.4.0→0.5.0 crossed the requirement `^0.4.0`
- dependency `zaino-encoding` 0.2.0→0.3.0 crossed the requirement `^0.2.0`
- dependency `zaino-indexes` 0.1.0→0.2.0 crossed the requirement `^0.1.0`
- dependency `zaino-mempool` 0.3.0→0.4.0 crossed the requirement `^0.3.0`
- dependency `zaino-primitives` 0.5.0→0.6.0 crossed the requirement `^0.5.0`
- dependency `zaino-proto` 0.7.0→0.8.0 crossed the requirement `^0.7.0`
- dependency `zaino-service` 0.1.0→0.2.0 crossed the requirement `^0.1.0`
- dependency `zaino-source` 0.4.0→0.5.0 crossed the requirement `^0.4.0`
- dependency `zaino-source-zcash-rpc` 0.1.0→0.2.0 crossed the requirement `^0.1.0`
- dependency `zaino-source-zebra` 0.3.0→0.4.0 crossed the requirement `^0.3.0`
### Fixed
- Security: a very long address string is refused at once. It was Base58-decoded, in time quadratic in its length, so one request of a few megabytes held a server thread for minutes to hours. It affected every address method of the public gRPC server (`GetTaddressTxids`, `GetTaddressTransactions`, `GetTaddressBalance`, `GetTaddressBalanceStream`, `GetAddressUtxos`, `GetAddressUtxosStream`), and `getaddressbalance`, `getaddresstxids`, `getaddressutxos`, `getaddressdeltas`, `validateaddress` and `z_validateaddress` on JSON-RPC. 0.11.0 is affected: upgrade. zebrad 8.0.0 fixes the same fault (GHSA-7vxv-9632-vrcj). A refusal now quotes at most the first 256 characters of an address.
- After a run of large blocks zainod could hold tens of GiB it had freed, until the host ran out: 33 GiB with 3 in use, on Testnet. Its allocator is now mimalloc, for its C and C++ as well, which returns freed memory to the system. zainod warns at start-up where the host or container has less than the recommended 16 GiB. Building it compiles mimalloc's C.
- Security: `GetTaddressBalanceStream` checks and counts every address as it arrives, and ends with `RESOURCE_EXHAUSTED` past 10,000, repeats included, as lightwalletd. It held up to 10,000 unchecked strings of up to 4 MiB before reading any as an address, and did not count repeats, so one client could exhaust the server's memory. 0.11.0 is affected: upgrade.
- `GetBlockRangeNullifiers` ignores the transparent pools, as the protocol requires: a request naming only `TRANSPARENT` or `PQ_TRANSPARENT` gets every shielded pool's nullifiers. It got blocks without any.
- `GetTaddressTransactions` and `GetTaddressTxids` answer a range above the tip with nothing, and refuse an inverted range wherever the tip is. Both answered the tip block's transactions, which are outside the range.
- gRPC refusals, as lightwalletd: a block hash that is not 32 bytes is `INVALID_ARGUMENT` (the height beside it was served instead); so are a `BlockRange` without a start or an end (`OUT_OF_RANGE` before) and an empty or oversized `SendTransaction` (an OK reply before); a bad `GetMempoolTx` exclusion is refused before the stream opens; a pool named twice is read once instead of refused. A refused address no longer reads as an error from the backing node.
- `GetLightdInfo` asks the validator for its build and subversion on every call, as lightwalletd does, instead of reporting the ones read at startup: a validator upgraded while zainod runs is reported as it now is. (zingolabs/zaino#314)
- `getblocksubsidy` always lists `fundingstreams`, as an empty list when no direct funding stream is active: from NU8 on Mainnet. It was left out, and mining pool software reads it unconditionally. zebrad 8.0.0 and Zakura 1.10.0 list it.
- `difficulty` and `verificationprogress` are served exactly as the validator reports them. They could be one floating-point step off, in the last digit.
- `getblock` serves `trees` with the pools the validator listed: an Ironwood tree of size 0, which Zakura lists from Ironwood's activation, is no longer dropped.
- `getrawtransaction` for a transaction Zaino does not know answers −5 `Transaction not found in mempool or best chain`, as zebrad and Zakura word it. It used the legacy node's wording.
- Found by comparing every method with Zakura and with zebra's PQ draft: `ping` and `gettxout` no longer fail where the validator answers `null`; `getblock` at a verbosity the validator refuses is −8 `invalid verbosity value`, not `block height not in best chain`; `getblockchaininfo` serves Zakura's `nsmValueBalanceZat`; verbosity 3 serves the `prevout` of a `pqvin` entry.
- `getrawtransaction` and `getblock` answer the `authdigest` of a v7 transaction with transparent or PQ inputs as zebrad 8.0.0 and Zakura 1.10.0 do (ZIP 248's `ZTxAuthTransH_v7`).
- `getblockchaininfo.valuePools` is exactly the validator's list: every pool it reports, under its names and in its order. A pool outside a fixed table of six failed the whole call (a validator reporting `fdldf`), and a pool the validator did not report was served as zero.
### Internal
- The NU8 live tests compare address validation with the validator for an all-uppercase Sapling and Unified Address and a Revision 0 Unified Address holding a PQ receiver; a Zakura test mines a coinbase paying a PQ receiver, serves the coin and spends it once mature. The live harness refuses a zebrad older than 8.0.0, its release candidates included. `docs/rpc_api.md` states where Zakura reads addresses differently from zebrad, which Zaino follows.
- The live suite crosses NU8 on zebrad 8.0.0 on both backends (`clientless/tests/nu8.rs`): a PQ coin funded and spent, with blocks, transactions, address queries, `sendrawtransaction` refusals and address validation compared with zebrad's. A PQ coin spent before it is mined, coinbases paying a PQ address and Ironwood, the light-wallet methods, funds removed from circulation, a reorg, a restart, history proofs and a frozen shielded pool are covered too. The Zakura tests gain the same refusal and uppercase lookup address cases, and need Zakura 1.10.0 or later.

## [0.11.0] - 2026-12-04
### Added
- `[serve] block_cache_mib` sets the memory for the encoded compact blocks every client shares (default 512, up from a fixed 64; 0 keeps none). `GetBlockRange` clients spread over more blocks than the cache holds each pay for their own read and encode, so a larger cache keeps throughput up when many wallets sync from different heights.
- `zainod --version` names the commit built, as `0.11.0+git.1a2b3c4d5`.
- `generate-config` writes a commented template instead of the serialised defaults: every setting with its meaning and values, optional ones commented out, and what to decide first. `docs/example_configs/zainod.toml` is that file and `zainod-full.toml` is it with the full set and JSON-RPC on; `zebrad.toml` is the Mainnet pair.
- `GrpcServerConfig::limits` (AP-02): per-connection concurrency limit (32), HTTP/2 stream limit (64) and keep-alive (60 s, 20 s timeout), each configurable; an excess stream waits on its connection.
- `[grpc_settings.limits]` reaches the gRPC server.
- The admin listener's `/livez` and `/readyz` are in a new `health` feature, on by default: a default build answers them when `[admin]` is set. `prometheus` turns `health` on and adds `/metrics`; a build without it answers `/metrics` with 404. A library user with `default-features = false` compiles no listener.
- `getstandardfee` is served over JSON-RPC, and `GetStandardFee` over gRPC (lightwallet-protocol v0.6.0), passed through from the validator.
- The `getstandardfee` JSON-RPC method, in zebrad's wire shape (`standard_fee` in zatoshis per logical action, `version`), and the `GetStandardFee` gRPC method (lightwallet-protocol v0.6.0: `feeZat`, `estimatorVersion`; `UNIMPLEMENTED` when the validator lacks it).
- An `[ingest]` table sets how hard the store's build works: `fetch_concurrency`, `resolve_concurrency`, `queue_bytes` and `writers`. Absent, the defaults apply as before. `zainodlib::config` re-exports `IngestConfig`.
- JSON-RPC: `getblockhash`, `getblockhashes`, `getnetworkinfo` and `ping` are served; errors carry the legacy code per method instead of one collapsed code; `getblockchaininfo.chainwork` is the real cumulative work (absent when unknown, never `0`); parameters follow zebrad v7 (`getblockheader` by height, optional `getblocksubsidy` height, `getrawtransaction` block hash, `getaddressutxos` paging).
- gRPC: `GetBlockRange` and `GetBlockRangeNullifiers` are served from encoded frames shared through the frame cache. Every stream ends at server shutdown, and shutdown is bounded by `serve.grpc.limits.shutdown_timeout_secs` (default 5) (AP-02).
- Admin `/readyz`: `200` while the daemon answers requests (a store still building does not make it unready), `503` otherwise; the JSON body lists every component's lifecycle and health and how far every index serves.
- gRPC `GetBlockHeaders`: a range of full block headers under `GetBlockRange`'s range rules, served from Zaino where it holds the header.
- gRPC `GetHistoryProof`: the ZIP 221 proof that a block is in the chain a tip's header commits to, from the `history_tree` index.
### Changed
- The defaults are Mainnet and the `zebra` validator: `network = "Mainnet"`, `validator.kind = "zebra"`, `validator.rpc_address = "127.0.0.1:8232"`, and a `[validator.read_state]` of zebrad's default cache directory and `127.0.0.1:8230` (they were `PubTestnet`, `zcash_rpc`, `127.0.0.1:18232` and none). A `[validator]` table that names no `[validator.read_state]` has none, so it must set `kind = "zcash_rpc"` or carry the table.
  _Migration:_ A config that relied on the defaults sets `network = "PubTestnet"`, `kind = "zcash_rpc"` and `rpc_address = "127.0.0.1:18232"` itself. A `[validator]` table without `kind` adds `kind = "zcash_rpc"`.
- `TonicServer` and `JsonRpcServer` report `ComponentStatus` through a `StatusCell`; the JSON-RPC server stops on the closing transition instead of polling for it; `zaino-status` dropped.
- `Indexer::statuses` replaces `status`; restart and shutdown decisions read `ComponentStatus` with the old precedence (closing first); `zaino-status` dropped.
- The default index set is `lightclient` (compact blocks, headers, treestates, subtree roots) instead of `full`. Transparent address, spent-outpoint and UTXO-set reads are the validator's unless their indexes are enabled; `GetHistoryProof` is `UNIMPLEMENTED` without `history_tree`. `generate-config` says so in its header, and `docs/example_configs/zainod-full.toml` shows the full set with JSON-RPC.
  _Migration:_ A config with no `[indexes]` table now builds `lightclient`, and with `delete_stale` (the default) deletes the indexes it no longer names at start. To keep them, set `set = "full"`, or name them in `enable` (for example `enable = ["history_tree"]`).
- `TxOutSetInfoWire::Empty` and `EmptyTxOutSetInfo` are removed: `gettxoutsetinfo` answers the set or an error, never `{}`. `TxOutSetInfoWire::from_domain` takes a `TxOutSetInfo`.
- The container image's health check asks `/livez` on the admin listener, where it ran `zainod --version`. The image turns the listener on at `ZAINO_ADMIN__LISTEN_ADDRESS`, default `127.0.0.1:9137`, and that variable takes precedence over `[admin]` in the config file.
- JSON-RPC shapes follow zebrad 7. `getmininginfo` serves zebrad's key set: no null keys, no difficulty, errors or miner fields (#33). `getpeerinfo` serves zebrad's full entry (#35). `gettxout` gains `version` (#36). `z_validateaddress` is `isvalid`, `address`, `address_type` and `ismine: false`: the legacy `type` key and the Sapling `diversifier` and `diversifiedtransmissionkey` are gone (#41). A `getblocksubsidy` funding stream with no address omits the key (#56).
- `getspentinfo` answers a spend still in the mempool, with height −1 as zcashd writes it; `SpentInfoWire::height` is `i64` and `from_domain` takes `zaino_state::Spend` (C4).
- `UnixTime::as_system_time` returns `Option<SystemTime>`, `None` past what the platform holds. A server task ending with an error or panic is logged on close. The crate denies panicking code in production.
- NU7 is recognised on Mainnet (height 3,543,405) and Testnet (height 4,465,026) with ZIP 259 consensus branch 0x77190ad9, from the zebrad 7.0.0 crates (zebra-chain 15, zebra-state 16, zebra-rpc 19). A zainod built on earlier zebra crates refuses to start against a zebrad 7.0.0 Mainnet validator, because the reported NU7 height is missing from its compiled schedule. Direct-reader deployments need zebrad 7.0.0, already run once so its state is in the v29 format.
  _Migration:_ Upgrade zebrad to 7.0.0 before this zainod when the direct reader is in use, and let it migrate its state (v28 → v29) before starting zainod. RPC-only deployments need zebrad 7.0.0 before Mainnet NU7 activation. Startup now fails if the validator's active or next-block consensus branch is unknown to this build: that means zainod is behind the validator and must be upgraded.
- Built against zebra-chain 15 and zebra-rpc 19 (zebrad 7.0.0); wire types expose their types.
  _Migration:_ Upgrade `zebra-chain` to 15 and `zebra-rpc` to 19.
- `IndexerError::Interrupted`: what `zainodlib::indexer::launch`, `spawn_indexer` and `start_indexer` return when shutdown is requested before the indexer serves.
  _Migration:_ A caller matching `IndexerError` exhaustively adds the variant; treat it as a requested stop, not a failure.
- **The daemon runs on `zaino-service`.** zainod no longer depends on `zaino-state` and names no zebra crate or type itself; zebra's code is linked only through the `zaino-source-zebra` adapter. It picks one validator source from config (`kind = "zebra"` with `[validator.read_state]`, or `kind = "zcash_rpc"`), spawns the service over it, and serves it. `zainodlib::indexer::launch` returns the task and a `ServiceHandle` (`wait_until_local`, `store_tip`, `is_caught_up`) and takes optional pre-bound listeners; `start_indexer` / `spawn_indexer` keep their roles.
- **New config layout.** Sections `[validator]` (+ `[validator.read_state]`), `[indexes]`, `[persistence]`, `[mempool]`, `[serve]`, `[serve.grpc]`, `[serve.jsonrpc]` and `[admin]`, with top-level `network` and `donation_address`. A key from the old layout is refused with a typed error naming its replacement. No validator credentials are sent when none are configured. See `packages/zainod/usage.md`.
- The served handlers are zainod's own: `serve::grpc::lightwallet` (the lightwalletd service and the indexed-tip service over `Backend<S>`) and `serve::jsonrpc::methods` (`methods(backend) -> jsonrpsee::Methods`). `JsonRpcServer::spawn` takes the method table. `GrpcClient`, `JsonRpcClient`, `grpc_routes` and the zebra-typed wire modules are removed; the JSON-RPC shapes are Zaino types pinned to JSON captured from zebra-rpc v7. The cargo feature `test_dependencies` is removed (serving on pre-bound listeners is part of the normal launch path); `fast-test-seam` stays and now sets the chain head's depth in zainod itself (1,001 blocks, or 100 with the feature).
- `GetLightdInfo.vendor` is "Umbriel Systems ZainoD". The startup banner no longer names a donation address. The container image is built from `docker/Dockerfile`; its entrypoint reads `ZAINO_PERSISTENCE__PATH` and `ZAINO_SERVE__JSONRPC__COOKIE_DIR`, and the build takes `ZAINO_GIT_COMMIT_ID` / `ZAINO_GIT_BRANCH` as build arguments.
  _Migration:_ A client that matched the old vendor string matches the new one. Build the image with `-f docker/Dockerfile` from the repository root; replace the old `ZAINO_STORAGE__DATABASE__PATH` and `ZAINO_JSON_SERVER_SETTINGS__COOKIE_DIR` variables with the new ones.
- Metrics: the store's are `zaino.store.*` (fetch, resolve, queue and writer waits, fold, commit, read; watermark, index tip and build target heights; blocks built, build failures, panics). The old finalised database's `zaino.db.*` and `zaino.sync.*` store metrics are no longer registered; nothing emits them.
- Upgrading from 0.10: with `[indexes].delete_stale = true` (the default) the first start deletes the 0.10 database directory, `<persistence.path>/<network>/v1`. Zaino no longer reads it; set `delete_stale = false` before that start to keep it. `docs/running.md` has an "Upgrading from 0.10" section.
- The `zaino-chain-store-zainodb` crate is removed. The store is `zaino-chain-store-service`; an existing zainodb directory is not read.
- The `experimental_features` and `transparent_address_history_experimental` features are removed; they gated nothing.
- Built against the zebrad 7.1.0 crates (zebra-chain 16, zebra-state 17, zebra-rpc 20). The state format stays v29. The direct reader no longer reads a block whose body zebrad is still writing as a truncated block: it answers from zebrad's JSON-RPC until the body is complete.
  _Migration:_ Upgrade zebrad to 7.1.0 before this zainod when the direct reader is in use.
- dependency `zaino-address` 0.1.3→0.2.0 crossed the requirement `^0.1.3`
- dependency `zaino-chain` 0.2.0→0.3.0 crossed the requirement `^0.2.0`
- dependency `zaino-chain-head` 0.3.0→0.4.0 crossed the requirement `^0.3.0`
- dependency `zaino-chain-head-service` 0.3.0→0.4.0 crossed the requirement `^0.3.0`
- dependency `zaino-chain-store-service` is first released, at 0.1.0
- dependency `zaino-component` 0.1.0→0.2.0 crossed the requirement `^0.1.0`
- dependency `zaino-encoding` 0.1.2→0.2.0 crossed the requirement `^0.1.2`
- dependency `zaino-indexes` is first released, at 0.1.0
- dependency `zaino-logging` is first released, at 0.1.0
- dependency `zaino-mempool` 0.2.3→0.3.0 crossed the requirement `^0.2.3`
- dependency `zaino-mempool-service` 0.2.3→0.3.0 crossed the requirement `^0.2.3`
- dependency `zaino-persistence-lsm-tree` is first released, at 0.1.0
- dependency `zaino-primitives` 0.4.0→0.5.0 crossed the requirement `^0.4.0`
- dependency `zaino-proto` 0.6.2→0.7.0 crossed the requirement `^0.6.2`
- dependency `zaino-rpc` 0.4.0→0.5.0 crossed the requirement `^0.4.0`
- dependency `zaino-service` is first released, at 0.1.0
- dependency `zaino-source` 0.3.0→0.4.0 crossed the requirement `^0.3.0`
- dependency `zaino-source-zcash-rpc` is first released, at 0.1.0
- dependency `zaino-source-zebra` 0.2.3→0.3.0 crossed the requirement `^0.2.3`
### Fixed
- With a zebrad validator read through its state, `getblockchaininfo` reported a lockbox pool and a chain supply short of the non-finalised blocks' amounts. It now reports zebrad's own.
- `GetLightdInfo`'s `buildDate` is the time of the commit built, in seconds since the Unix epoch, where it was `unknown` unless the build set `SOURCE_DATE_EPOCH`. The container image takes it as the `ZAINO_GIT_COMMIT_DATE` build argument, and the Nix package from the flake.
- A build with no git installed completes, reporting its commit and branch as `unknown`, where the build script panicked.
- Start-up says what it is doing: each step (probing the validator, checking its network, opening zebra's state, waiting for it to reach the tip, building the chain head, serving) is logged as it begins and ends, and a step still running logs every 10 seconds. A start against a large zebrad no longer sits silent after `connecting to the validator`.
- The gRPC server sets `TCP_NODELAY` on accepted connections. Without it every small response waited on the client's delayed ACK, about 40 ms per call.
- `getblockheader` writes the nonce, `finalsaplingroot` (all zeros below Sapling) and `blockcommitments` as zebrad does; `getblockdeltas` writes the nonce reversed, as zcashd does, and gains `chainwork` (C1).
- A JSON-RPC or gRPC server that fails to start (say, its port in use) is a startup error, not a panic. A failed ctrl-c listener and a failed admin connection are logged rather than ignored. The crate denies panicking code in production.
- zainod no longer hangs or runs on through a failure. A component that fails for a fault of Zaino's own (a stopped zebra state syncer, a panicked task, a store failure, a stopped admin endpoint) ends zainod with an error naming each failed component and its cause. Where every failure was the validator not answering, zainod restarts after 5 seconds doubling to 60, five times in a row at most, instead of at once and without limit. Start-up waits on the validator and the chain head are bounded. A store that does not flush at shutdown, and shutdown signals that cannot be listened for, are errors, not a clean exit.
- A request has 300 seconds to answer on gRPC and JSON-RPC. A gRPC stream cut by shutdown ends with `UNAVAILABLE` instead of ending as if complete. JSON-RPC shutdown waits 5 seconds for open requests instead of without limit, and its status is `Offline` once its task has ended. `getinfo` leaves `errorstimestamp` out when the validator sent none instead of sending 0. A store or zebra state path left to its default is refused when neither `XDG_CACHE_HOME` nor `HOME` is set, instead of falling under `/tmp`. The admin endpoint failing to start fails start-up. The status line shows the validator source and the store sync, and `not configured` for an unconfigured JSON-RPC server.
- `getaddressbalance`, `getaddresstxids`, `getaddressutxos`, `getaddressdeltas` and `getstandardfee` serve the legacy error code their error carries (zebrad's `-5`/`-8`, `-32601`) instead of a generic one; an unreachable validator on these methods is `-32603`.
- SIGTERM and ctrl-c stop `zainod` while it is still starting: it stops the step it is on, flushes the store if that is already open, and exits 0. The signals were listened for only once it served, so a container (where `zainod` is process 1) ignored `docker stop` and a pod teardown throughout start-up, which includes the wait for zebrad to reach its tip, and was killed when the grace period ran out.
- Verbose `getrawtransaction` is the validator's object for every transaction Zaino's state knows: best chain, side chain (`height` −1, `confirmations` 0) and mempool. `getaddressdeltas` checks its addresses as the other address methods do.
- The validator's activation schedule is verified against the configured `network` for the generic `zcash_rpc` source as it is for `zebra` (`IndexerError::Network`). A panicked gRPC stream task ends its stream with `INTERNAL` instead of as if it had finished. `getblockhash` past the tip answers zebrad's invalid-params error.
- `GetLightdInfo` refuses (`INTERNAL`) a validator whose upgrade schedule has no Sapling activation instead of reporting activation height 0.
- A start-up, exit or shutdown error is printed with its whole cause chain. `service error: index set` is now `service error: index set: headers is disabled but compact_block depends on it`.
- An index set that cannot be built is refused when the configuration is loaded, before the validator is connected to. The error names the key, the indexes involved and what to change: an index in `indexes.disable` that an enabled index depends on, or a name in `indexes.enable` / `indexes.disable` that is not an index. The default configuration lists each index's dependencies.
- The first `Zaino status check` line is logged as serving starts, not ten seconds later.
- A block range passed to a busy validator no longer fails with `INTERNAL` "validator unreachable: http status 429". Zaino holds its own load under the validator's limit and retries a busy answer.
- A validator read that got no answer is worded the same over gRPC and JSON-RPC: how it failed ("validator unreachable", "validator did not answer in time", "validator busy", "validator refused Zaino's credentials", "validator read failed"), then the cause. JSON-RPC answered −32603 with the bare cause. A busy validator is `UNAVAILABLE` over gRPC.
- A failure inside a `GetBlockRange`, `GetBlockRangeNullifiers` or `GetBlockHeaders` stream carries its own gRPC code, as every other RPC does: `UNAVAILABLE` while the store is building or the validator is busy, `UNIMPLEMENTED` for a read this deployment does not serve, `INVALID_ARGUMENT` for a range the validator rejects. It was `INTERNAL` whatever the failure. The message is unchanged.
- With a zebrad validator, block ranges passed to the validator make no JSON-RPC calls (about 100 `getblock` calls per request before, in a mainnet run on the `empty` index set), and a `getblockheader` no index covers is answered from zebrad's state.
- zainod restarts when zebra's state syncer ends, which starts a new one, instead of exiting; the failure names why the syncer ended. At start-up a syncer that ends is started again for five minutes before zainod exits with the cause.
### Security
- Dependencies are updated to their latest compatible versions, clearing sixteen RustSec advisories, among them four in rustls and one each in rustls-webpki, h2 and tokio. The four that remain have no patched version and come through the zebra crates.
### Internal
- Initialises logging through `zaino-logging`, resolves addresses through `zaino_rpc::net`, takes its configuration types from `zaino-primitives` and `zaino_state::legacy`, and owns `ValidatorConfig` (`zainod::config`).
- Takes the rustls provider from `zaino-rpc` instead of `zaino-common`.
- The example configurations and the guides use `127.0.0.1:9137` for the admin listener.
- The dependency on `zaino-persistence-lsm-tree` is inherited from the workspace, so it carries a version and the crate can be published.
- `docs/running.md` gives the minimum zebrad as 7.1.0 and the network names as `Mainnet | PubTestnet | Regtest`. A rustdoc link to a private module is a code span.

## [0.10.2] - 2026-10-09
### Changed
- dependency `zaino-chain-head-service` 0.2.0→0.3.0 crossed the requirement `^0.2.0`
- dependency `zaino-rpc` 0.3.0→0.4.0 crossed the requirement `^0.3.0`
- dependency `zaino-state` 0.10.0→0.11.0 crossed the requirement `^0.10.0`

## [0.10.1] - 2026-09-26
### Added
- The gRPC server offers `zaino.index.v1.IndexedTipService`, a Zaino extension that lets a client wait for a newly indexed block without polling. The lightwalletd protocol is unchanged.
- The metrics listener (`metrics_endpoint`) runs on its own thread and runtime and also serves `/livez` (fails once the indexer loop stops reporting for 30s).
- Graceful shutdown on `SIGTERM`, through the same close path as an internal shutdown.
- Process metrics (`process_cpu_seconds_total`, `process_resident_memory_bytes`, fds, threads) sampled on scrape, `zainod.restarts_total`, and explicit bucket ladders for every histogram (none scrape as summaries any more).
### Changed
- dependency `zaino-chain-head-service` 0.1.1→0.2.0 crossed the requirement `^0.1.1`
- dependency `zaino-rpc` 0.2.1→0.3.0 crossed the requirement `^0.2.1`
- dependency `zaino-serve` 0.8.0→0.9.0 crossed the requirement `^0.8.0`
- dependency `zaino-state` 0.9.0→0.10.0 crossed the requirement `^0.9.0`
### Fixed
- A `metrics_endpoint` configured on a binary built without `prometheus` now warns instead of being silently ignored; a non-private bind warns that the listener is unauthenticated.
- A `metrics_endpoint` that fails to bind now fails startup with the error, instead of leaving the process running with no `/metrics`, no `/livez`, and no upkeep of the recorder's histogram samples. The listener is bound before the recorder is installed.

## [0.10.0] - 2026-09-11

### Added
- Metric descriptions for `zaino.db.read_seconds`, the finalised-database
  read latency labelled by `op` (the wallet-sync path is
  `op="compact_chunk"`), and `zaino.db.corrupt_rows_total`. The
  `prometheus` feature is off by default.
- A test-only `fast-test-seam` feature, forwarding to zaino-state's, which
  shrinks the non-finalised depth for the live tests.
### Changed
### Deprecated
### Removed
- **Breaking** — the `zcashd_support` feature. Zaino no longer supports
  zcashd as a backing validator.
- Descriptions for `zaino.mempool.transactions` and
  `zaino.mempool.tip_changes_total`, which no crate emits.
### Fixed

## [0.9.0] - 2026-08-28

### Added
- An `fs_mode` field on the periodic `Zaino status check` log line, reporting
  whether finalised-state reads are served by the persistent database
  (`persistent`), by the ephemeral passthrough during sync or migration
  (`ephemeral(syncing)`), or by a process configured with
  `ephemeral_finalised_state = true` (`ephemeral(configured)`). `chain_state:
  Ready` alone is ambiguous — the passthrough reports `Ready` identically to a
  synced on-disk index — so containerised tests should gate startup on
  `fs_mode: persistent`, or on the `finalised state online` log line, rather
  than on `Ready`.
- Metric descriptions for `zaino.db.finalised_ephemeral`,
  `zaino.db.accumulator_built_height` and
  `zaino.db.accumulator_rebuild_active`. Note the `prometheus` feature is off
  by default, so these are inert unless explicitly enabled.
### Changed
### Deprecated
### Removed
### Fixed

## [0.8.0] - 2026-08-14

### Added
- `zaino.mempool.coherence_frozen_seconds` metric description: how long
  tip-coherent mempool reads have been frozen. Brief spikes are normal tip
  transitions; a sustained non-zero value means the validator tip and Zaino's
  have stopped agreeing and those reads are unavailable.
- `[mempool]` config section — `max_cost_bytes` (default 128 MiB, the mempool
  memory backstop), `poll_interval_ms` (default 500), `metadata_min_interval_ms`
  (defaults to the poll interval; raising it trades mempool latency for validator
  load) and `max_exclude_count` (default 1024). Every field is optional and an
  absent section keeps the built-in bounds, so existing config files are
  unaffected. This makes the mempool capacity bound operator-configurable.

  `poll_interval_ms = 0` is rejected by `check_config` with a named error. It is
  not a slow mempool but a crash: the poll and coherence loops both build a
  `tokio::time::interval` from it, and a zero period aborts at startup. The
  operator sees a configuration error instead. `metadata_min_interval_ms = 0` is
  deliberately still accepted — it is a `>=` floor, so zero means "no coalescing
  beyond the poll cadence".
### Changed
- The daemon builds on the new source stack (`zaino-source-zebra`) via
  `zaino-state`. No configuration change: the `[validator] connection` selector
  (`rpc` / `direct`) means the same thing, and now chooses whether the composite
  is constructed with a read-state adapter alongside its RPC one.
### Deprecated
### Removed
- The outbound RPC metric *names* moved to `zaino-rpc`, which is the crate that
  emits them. Registration and the metric descriptions stay here, so the
  exported metrics are unchanged.
- `zcashd_support` no longer forwards to `zaino-state`, which gates nothing
  under it; it forwards to `zaino-serve` alone.
### Fixed
- The startup validator probe returns an error instead of calling
  `std::process::exit(1)` from inside a library, so the daemon controls its own
  shutdown path on an unreachable validator.

## [0.7.0] - 2026-08-04

### Added
### Changed
- Bumped the bundled crate dependencies: `zaino-proto` 0.3.0, `zaino-state`
  0.6.0, `zaino-fetch` 0.4.1, and `zaino-serve` 0.5.1.
- CI now gates on duplicate Rust logic (the workbench `check-code-duplication`
  check).
- ADR 0007 records the block-persistence row-set boundary.
### Deprecated
### Removed
### Fixed

## [0.6.0] - 2026-07-13

### Added
- Ironwood (NU6.3) / V6 transaction support, end to end through the
  workspace crates: V6 parsing and ironwood extraction (`zaino-fetch`),
  `ironwoodActions` in served compact blocks (`zaino-proto`, on by
  default), and ironwood treestate roots in the chain index
  (`zaino-state`).
### Changed
### Deprecated
### Removed
### Fixed

## [0.5.0] - 2026-07-02

### Added
- `[storage.database]` config gains `sync_checkpoint_interval` (seconds, default
  120) — the bulk-sync write-batch flush interval, which also bounds the window of
  unflushed (`NO_SYNC`) writes at risk on a hard kill / eviction.
- `[storage.database]` config gains `accumulator_rebuild_memory_size` (GiB,
  default 8) — a dedicated heap budget for the txout-set accumulator rebuild,
  separate from `sync_write_batch_size`.
### Changed
- **Breaking** — `[storage.database] sync_write_batch_bytes` (bytes) is renamed
  to `sync_write_batch_size` and is now given in **GiB** (default 8). It now
  budgets only the bulk-sync block buffer; the accumulator rebuild uses the new
  `accumulator_rebuild_memory_size`. See the `zaino-common` changelog.
- **Breaking** — unknown keys under `[storage.database]` now fail config parsing
  loudly (e.g. a stale `sync_write_batch_bytes`) instead of being silently ignored
  and falling back to the default budget.
### Deprecated
### Removed
### Fixed
- Zaino no longer silently falls back to a large default write/rebuild budget when
  an old `[storage.database]` key is present — the silent fallback to the (former
  32 GiB) default is what OOM-killed nodes at mainnet chain tip (e.g. a 16 GiB
  pod), and the kill, under `NO_SYNC`, then corrupted the on-disk database.

## [0.4.1] - 2026-06-18

### Changed
- Bump zaino-proto dependency from 0.1.2 to 0.1.3 (crates.io publish fix;
  no code changes).

## [0.4.0] - 2026-06-17

### Added
- New `allow_unencrypted_public_json_rpc_bind` build feature. The JSON-RPC
  interface has no transport encryption and is now restricted to private /
  loopback bind addresses by default; this feature lifts that restriction for
  deployments on trusted private networks where encryption is handled
  externally. It logs a `WARN` on startup when enabled.
- New `ephemeral_finalised_state` config option (default `false`). When `true`,
  Zaino runs without a persistent finalised-state database: finalised reads are
  served directly from the backing validator via an ephemeral passthrough. Useful
  for disk-constrained or disposable deployments.
### Changed
### Deprecated
### Removed
### Fixed
- `check_config` now rejects JSON-RPC bind addresses that are not private or
  loopback (matching the existing gRPC enforcement). Previously no bind-scope
  check was applied to the JSON-RPC server, so an operator could expose the
  unencrypted interface on a public address with no warning (Z-02 /
  Zellic #48480).
- Upgrading a cached database to finalised-state DB v1.2.0 no longer appears to
  hang on large (e.g. mainnet) caches. The v1.1.0 -> v1.2.0 migration now builds
  a reverse transaction-id index so previous-output resolution is fast, runs as
  a re-entrant two-stage backfill, and logs progress. Caches built by
  0.4.0-alpha.1 are detected and repaired automatically on startup.

## [0.3.1] - 2026-05-22

Re-release of 0.3.0 to publish the binary's container image under the
new `zainod` Docker Hub repository alongside the legacy `zaino`
repository (#1133). No functional changes to the binary or
`zainodlib` API since 0.3.0.

## [0.3.0] - 2026-05-19

### Added

- **Breaking** — `zainodlib::config::ZainodConfig` gains a new
  optional field `donation_address: Option<DonationAddress>` (#1008).
  Adding a public field to a public struct without
  `#[non_exhaustive]` is a breaking change under
  [RFC 2008](https://rust-lang.github.io/rfcs/2008-non-exhaustive.html)
  (consumers that construct `ZainodConfig` via a struct literal must
  add the new field). TOML configs from 0.2.0 continue to load — the
  field defaults to `None` when absent.

### Changed

- `LightdInfo.version` now reports the running `zainod` binary
  version rather than the `zaino-state` library version (#1061). The
  binary's `env!("CARGO_PKG_VERSION")` is threaded through
  `StateServiceConfig` / `FetchServiceConfig` via the new
  `indexer_version` field on the shared `CommonBackendConfig`
  payload introduced in `zaino-state` 0.2.0.

### Fixed

- Restart path no longer crashes early when the validator's readiness
  signal arrives before the indexer's status is observed (#962).

## [0.2.0] - 2026-03-26

Initial post-yank release on crates.io. Previous `v0.1.2` (Aug 2025)
was yanked.

Contents include the `zainodlib::cli` module (`Cli`, `Command`,
`default_config_path`), the top-level `run(config_path)` async
entrypoint, the `Indexer<Service: ZcashService + LightWalletService>`
generic type with `start_indexer` / `spawn_indexer` free functions,
the `ZainodConfig` (renamed from `IndexerConfig`) loaded via
`config-rs`, `generate_default_config()` + `GENERATED_CONFIG_HEADER`,
and `load_config_with_env`.
