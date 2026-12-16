# Changelog
All notable changes to this library will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this library adheres to Rust's notion of
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.2.0] - 2026-12-16
### Added
- `BlockSpec::padded(n)` gives each spend `n` more outputs, for blocks as full as consensus allows.
- `MockChain` implements `OneShotGetMempoolVerbose` as zebrad answers it, and `contract::mempool` holds the listing to the other mempool ports.
- `MockChain::set_node_version` changes the build and subversion `getinfo` reports, as an in-place upgrade of the node does.
- The address ports hold PQ coins under their lookup addresses, `get_spent_info` names a PQ spender's input list, and `get_block_deltas` lists PQ inputs and outputs. `contract::pq_address_index` checks a source's PQ address index, and `contract::address_index` that legacy coins are script-locked.
- NU8 blocks are v7: a coinbase with its coinbase bundle and spends with a stated fee, built by `zaino-encoding`'s encoder; a transaction adding notes stays v5 or v6. `BlockSpec` gains `pq_funds` and `pq_spends`. From NU8 the value pools count PQ coins and lockbox deposits. `undefined_pq_pair_transaction` builds a transaction a decoder must refuse.
- `Upgrade::Nu8` can be scheduled, and behaviour that starts at NU7 holds under later upgrades.
### Changed
- Coinbases follow consensus. Each claims the Regtest block subsidy and the miner's share of its block's fees, pays the founders' reward before Canopy, and from NU7 leaves six tenths of the fees out of circulation; a v7 coinbase states the scheduled subsidy and its funding streams' lockbox deposits. `get_block_subsidy` answers that schedule, and `nsm_value_balance` is reported at every height. The deferred lockbox is funded from NU6 (12 hundredths by default) and NU6.1's activation block pays `LOCKBOX_DISBURSEMENT` from it, as Zakura requires. A schedule must be one zebrad and Zakura both run (`Activations::validate`, `ScheduleError`): `Activations::through` puts NU6.1 and later one height above NU6, so the default schedule has NU6.1 and NU6.2 at height 2. `contract::issuance` checks a source's coinbases against its subsidy. `Activations::with_lockbox_streams`, `activation`, `since` and `from`, `LockboxStreams` and `SubsidyError` are new. `NodeFacts::subsidy` and `COINBASE_OUTPUT` are removed; `NodeFacts::lockbox_streams` is new. The genesis coinbase pays nothing.
  _Migration:_ Read a coinbase output's value from the chain. Schedule every upgrade below the last one, with NU6 below NU6.1. Give a network an FDLDF stream with `Activations::with_lockbox_streams`, and expect `get_block_subsidy` to answer the schedule's subsidy.
- Verbose transaction objects and `gettxout`'s `scriptPubKey` come from `zaino-encoding`'s renderer, for every version, instead of zebra-rpc's builder. `BlockSpec` has new public fields.
  _Migration:_ Construct `BlockSpec` with `..BlockSpec::default()`. `MockChain::zebrad_transaction` stays zebra-rpc's JSON and answers `None` for a v7 transaction.
- dependency `zaino-encoding` 0.2.0→0.3.0 crossed the requirement `^0.2.0`
- dependency `zaino-primitives` 0.5.0→0.6.0 crossed the requirement `^0.5.0`
- dependency `zaino-source` 0.4.0→0.5.0 crossed the requirement `^0.4.0`
- dependency `zaino-source-zcash-rpc` 0.1.0→0.2.0 crossed the requirement `^0.1.0`
### Fixed
- The `fdldf` value pool is listed at every height, empty before NU8, as zebrad 8.0.0 and Zakura 1.10.0 list it. It was listed from NU8 only.
### Internal
- Tests hold the mock's NU8 blocks to zebra's own parse at `Full`, and its v7 transaction objects to zebra-rpc's builder.
- Reports no shielded pool freezes, as a zebrad with none set.
- A verbose block lists a tree only where it holds notes, as zebrad.
- The subsidy is answered at every height: NSM reissuance (ZIP 237) never starts on the mock's schedules, by zebra's rule.

## [0.1.0] - 2026-12-04
### Added
- `MockChain::forget(hash)`: a side-chain block the validator no longer serves, as once it leaves the non-finalized state.
- `MockChain::fee_at(height, index)`: a transaction's fee from the chain alone, the oracle for served fees.
- `getnetworkinfo` as zebrad 7 answers it, `ping`, and the `node_status` contract.
- New dev-only crate: `MockChain`, one deterministic fake validator implementing every `zaino-source` port as real validators answer; `ChainBuilder` for synthetic chains (spends, shielded notes with consistent roots, treestates and subtrees, branches); controls for serving, mining, reorgs, mempools, faults and call counts; and `contract`, the source contract checked through the ports, for the mock and live validators alike.
- `MockChain::call_log` records every call with its arguments (`Call`, `CallArg`), and `calls` counts from it (now `usize`). `peak_in_flight` reports the most concurrent calls; each call yields once so concurrent calls overlap. `know(block)` adds a side block. `NodeFacts::chainwork` (default true) set false answers no chain work, as zebra does.
- Every built block is real consensus bytes, in the format its height's upgrade requires (v1, v3, v4, v5, v6), with its domain block parsed from them: txids, merkle roots and hashes are real. `Activations` is now one network-upgrade schedule (`Upgrade`, `through`, `at`) setting formats, branch ids, active pools and `NodeFacts.upgrades`; the default is every upgrade through NU6.2 at height 1. `ChainBuilder::notes` spreads notes across blocks; a spec over a block's bytes or before its pool activates panics.
- Built chains have real note commitment trees: roots, treestates (zcashd's legacy encoding) and completed subtree roots are hashed from the notes (Sapling: Pedersen; Orchard and Ironwood: Sinsemilla), and Orchard-shaped bundles anchor to their tree's root after the parent. A block without notes reuses its parent's tree. A completed subtree costs ~3–4 s of CPU to build.
- Verbose `getblock` at verbosity 2 and 3 is rendered by zebra-rpc's `TransactionObject` builder over the served best chain and read through the adapter's parser; the `chain_info` contract checks every verbosity.
- `Activations::activation_heights()`: the schedule as a regtest node is configured with it, so code under test takes the chain's own network.
- `NodeFacts::subtree_pools` (default all three, as zebra): a pool left out is refused as `PoolUnavailable`, as zcashd refuses Ironwood. `contract::subtrees` checks all three pools, Ironwood answered or refused.
### Changed
- `MockBlock::size` is removed: the block's own `Block::size()` is the one size, and the mock's `getblockdeltas` answers it.
- `MockChain` implements `OneShotGetCompactBlock` (call log name `get_compact_block`) in place of `OneShotGetPreIndexCompactBlock`; `contract::compact_blocks` checks a compact block against its block and its verbose form under three filters.
  _Migration:_ Call logs and `fail_ports` name `get_compact_block`.
- `get_chain_tips` is refused as zebra refuses it unless `NodeFacts::chain_tips` is set (zcashd); the contract accepts both.
- Spends follow consensus: a block spends its parent's ordinary outputs, then the coinbase maturing at its height (`COINBASE_MATURITY`, 100), and never the genesis coinbase, so no block spends before height 101. `ChainBuilder::matured()` fills blocks through height 100. `BlockSpec::chained(n)` spends outputs from earlier in the same block. Coinbase output `n` pays `COINBASE_OUTPUT + n`, so every output is distinct. `MockBlock` gains `spendable`.
- `NodeFacts::network_sol_ps` is removed: `get_network_sol_ps` computes zebrad's solution rate for the window and height asked, and `get_mining_info` answers as zebrad (the last block's size and count, no difficulty, `blocks` 0 with no tip). `get_node_info` always carries `errors_timestamp`; `get_tx_out` carries the transaction's version and zebra-rpc's `scriptPubKey`.
- Mock parity with zebrad (#55). `get_difficulty` is the next block's expected difficulty by zebrad's division. `NodeFacts::standard_fee` is a switch (`bool`): `get_standard_fee` computes ZIP 317's marginal fee for the block after the tip, or is `Unsupported`. `get_block_subsidy` answers at any height, from NU7 only up to the block after the tip. `get_mempool_txids` is sorted as displayed and `get_mempool_metadata` carries an entry time. `get_transaction` on a transaction without bytes is a fault, not empty bytes.
### Fixed
- The mock refuses another network's address as `InvalidAddress`, and `contract::address_index` takes such an address and checks every port refuses it.
- `get_address_txids` reads its range as zebrad does (clamped to the tip, an end of 0 the tip) instead of refusing a bound past the tip (#42).
- Mock blocks no longer carry tree sizes the real adapters never supplied; the sizes stay on the mock's tree roots, where both adapters answer them.
- Matches zebrad where it did not: treestates carry all 31 parent slots, and genesis outputs are in no address's history and not in `get_tx_out` (never spendable, so in no UTXO set or address index). The contract checks both.
- `get_block_header` names genesis's all-zero parent, as zebrad does; `get_block_deltas` carries chainwork under `NodeFacts::chainwork` (#12).
- The crate denies discarded results (#53).
- The source contract's `tree_roots` check asserts a pool has a root exactly from its activation.
- Difficulty uses the public Testnet's own proof-of-work limit (it used Mainnet's) and zcashd's computation.
### Internal
- The mock's `getblockdeltas` `mediantime` uses `zaino_consensus::median_time_past`.
