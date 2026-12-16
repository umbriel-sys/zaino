# zaino-source-mock

One deterministic fake validator for every crate's tests (D-87): `MockChain`
implements every `zaino-source` port, and answers exactly as a real validator
does (D-88). Add it as a dev-dependency; never hand-roll a source.

## A chain

`ChainBuilder` builds synthetic chains, the same specs always giving the same
chain:

```rust,ignore
let chain = ChainBuilder::new()           // regtest, upgrades through NU6.2 at height 1
    .block(BlockSpec::default().notes(ShieldedPool::Orchard, 5))
    .notes(ShieldedPool::Sapling, 66_000) // as many per block as fit
    .matured()                            // empty blocks through height 100
    .blocks(4)                            // each with one spend
    .block(BlockSpec::spends(3).chained(2))
    .build();
```

Every block is real consensus bytes (`MockBlock::raw`) in the format its
height's upgrade requires (v1, v3, v4, v5, v6), and its domain block is
parsed from them: txids, merkle roots and hashes are real. The builder parses
at `Light`; the mock's own tests check every block shape at `Full` against
zebra. One schedule, `Activations` (network-upgrade heights), sets the
formats, branch ids and active pools, and `ChainBuilder::with` reports it as
`NodeFacts.upgrades`. Code under test that takes a network gets the same
schedule from `Activations::activation_heights()`.

`Upgrade::Nu8` can be scheduled, and "from NU7" behaviour holds past it. From
NU8 every transaction without shielded notes is v7 (ZIP 248), built with
`zaino-encoding`'s encoder: the coinbase by its coinbase bundle (its
`nExpiryHeight` the block's height, no input), a spend with its stated fee. A
transaction adding notes stays v5 or v6, which NU8 still admits, so an NU8
block mixes versions. `BlockSpec` has two fields for NU8, each a panic
before it:

- `pq_funds`: transactions each spending one legacy output (after the
  `spends`) to a PQ output (ZIP 273);
- `pq_spends`: transactions each spending one PQ coin the parent's
  `pq_funds` created, to a legacy output.

Every coinbase above genesis claims what zebrad and Zakura have a Regtest
coinbase claim (`src/subsidy.rs`): the scheduled block subsidy (no slow
start, a 144-block pre-Blossom halving interval, a third of it from NU7's
spacing) and the miner's share of the block's fees (all of them before NU7,
four tenths rounded up from it), with the founders' reward as an output of
its own before Canopy. A v7 coinbase's bundle states the subsidy, the fees
and the lockbox deposits. Deposits come from the schedule, not the block:
its `LockboxStreams { deferred, fdldf }`, in hundredths of the subsidy, the
deferred one from NU6 (12 by default) and the FDLDF one from NU8 (none by
default; `Activations::with_lockbox_streams` sets both). The block NU6.1
activates at pays `LOCKBOX_DISBURSEMENT` from the deferred lockbox to
`LOCKBOX_DISBURSEMENT_ADDRESS` (ZIP 271), which Zakura requires of every
network. The genesis coinbase pays outputs of nothing.

A schedule is one both validators run, or the builder panics
(`Activations::validate`): no upgrade without those before it, none below
an earlier one, and NU6.1 above an NU6 whose stream funds the lockbox. So
`Activations::through(last, height)` puts the upgrades through NU6 at
`height` and those from NU6.1 at the height above, and the default schedule
has NU6 at 1 and NU6.1 and NU6.2 at 2.

`subsidy_tests` holds the schedule to zebra-chain's own functions, runs
zebra's subsidy and miner-fee consensus checks on the builder's blocks, and
pins the coinbases and lockbox pools zebrad and Zakura mined on
Regtest with the same schedule. NSM reissuance (ZIP 237) never starts on
these schedules, by zebra's own rule, at any height.
`undefined_pq_pair_transaction` is a v7 transaction
with a PQ output no upgrade defines, for a decoder's refusal. The `Full`
check covers v7 blocks too.

A spec a chain cannot hold panics: notes in a pool not yet active, or more
than a block's 2 MB (`SAPLING_PER_BLOCK`, `ACTIONS_PER_BLOCK`); spread notes
with `ChainBuilder::notes`.

Each coinbase pays its claim over `FAN` outputs to `MINER_SCRIPT`, output
`n` paying `n` zatoshis more than the first and the last the remainder, so
every output is distinct. Spends pay
`RECIPIENT_SCRIPT` and follow consensus, so a real validator would accept
every chain:
- `BlockSpec::spends(n)` spends the parent's ordinary outputs first (allowed
  one block deep), then the outputs of the coinbase maturing at the block's
  height (`COINBASE_MATURITY`, 100 blocks);
- the genesis coinbase is never spent, so before height 101 there is nothing
  to spend: `ChainBuilder::matured()` fills blocks through height 100;
- `BlockSpec::padded(n)` gives each spend `n` more outputs, of nothing: with
  `chained`, blocks as full as consensus allows.
- `BlockSpec::chained(n)` adds transactions each spending the output of the
  transaction before it in the same block;
- `n` is a maximum: fewer are made where fewer are spendable.

Spends follow the parent's state, so they are valid on every branch.
Commitment trees are real: roots, treestates (the legacy encoding as zebrad
writes it, all 31 parent slots) and completed subtree roots are hashed from the
notes, and each
Orchard-shaped bundle anchors to its tree's root after the parent.
`block_commitments` is a tag.

Real hashing has a price: a completed subtree is 65,536 notes, ~3–4 s of CPU
to build (Pedersen). Keep shared test chains note-light and build a subtree
only in the tests about subtrees. A block without notes reuses its parent's
tree, unhashed.

`BlockSpec::seeded` gives a branch distinct
hashes; `next_block` builds one block on any parent. `NodeFacts` holds what a
node reports about itself (network, schedule and lockbox streams, version,
peers, fees). `NodeFacts.network` chooses how addresses and the chain's name
are written and nothing else: whatever it says, the chain follows the
Regtest rules above on its own schedule, as a configured test network does. A `MockChain::new` over blocks built on a schedule takes that
schedule's `upgrades()` and `lockbox_streams()` in its facts, as
`ChainBuilder::build` sets them.

## Driving it

A test keeps a clone and drives the chain while the code under test holds
another:

- `serve_to(h)` / `mine(n)` / `mine_silent(n)`: serve the loaded chain up to
  a height, then mine more (waking `subscribe_to_blocks_received`);
  `mine_ahead_of_mempool` holds the mempool ports behind.
- `extend(block)`, `reorg(height, blocks)`: displaced blocks stay known by
  hash, as a side branch (`get_chain_tips`, `NonBestChain`). `know(block)`
  adds a side block directly; `forget(hash)` drops one, as a validator does
  once a side chain leaves its non-finalized state.
- `set_mempool(Mempool::Explicit(..))`; by default the mempool is the next
  block past the mempool height.
- `set_node_version(build, subversion)`: what `getinfo` reports from then
  on, as after an in-place upgrade of the node.
- Faults: `fail_next(n, mode)`, `fail_ports(&["get_block"], count, mode)`,
  `set_failing(bool)`; quirks: `answer_stale_roots(n)`.
- `script_send(bytes, answer)`: `send_raw_transaction` validates nothing and
  answers as scripted (unscripted bytes are `Rejected`).
- `fee_at(height, index)`: a best-chain transaction's fee from the chain
  alone (what its inputs spend, less its transparent outputs, plus every
  pool's value balance; zero for the coinbase), the oracle for served fees.
- `call_log()` (every `Call { port, arg }` in order), `calls("get_block")`,
  `sent()`, `shutdown_called()`: what was asked.
- `peak_in_flight()`: the most calls ever in flight at once. Each call yields
  once before answering, so concurrent calls overlap.

Raw-byte ports answer only for blocks carrying their bytes (`MockBlock::raw`):
every built block does; a hand-made `MockBlock` may not.

## The contract

`contract::{blocks, tree_roots, treestates, transactions, side_chain,
subtrees, address_index, pq_address_index, mempool, chain_info, issuance}`
check, through the ports alone, what
every source must answer: heights and hashes agree and link, refusals are the
ports' domain errors (an unknown hash, a height past the tip, a malformed
address or one for another network), treestates carry no root, genesis
outputs are in no UTXO set and no address's history, address
deltas carry credits and debits that sum to the balance, every credit is spent (per `getspentinfo`, absent
from `gettxout`) or a UTXO, every coinbase claims what `getblocksubsidy` and
its block's fees allow, and more. They discover the chain through the
source checked, so they can run against any source; today they run against
the mock only (the live suite does not depend on this crate).

A verbose `getblock` at verbosity 2 and 3 renders each transaction with
`zaino_encoding::render_transaction` (prevouts from the served best chain),
for every version: the object an adapter reading the validator holds, which
`zaino-encoding`'s tests hold equal to zebra-rpc's own builder for v1–v6.
`chain_info` checks every verbosity names the block's hash, height, parent
and transactions.

`get_transaction` answers at either verbosity and, as zebrad, looks in the
mempool first, then the best chain, then side blocks; its object is the same
renderer's (a side-chain one with its block and no height, a mempool one
unplaced). `MockChain::zebrad_transaction(txid)` is zebra-rpc's builder's
JSON, the oracle for a transport's verbose `getrawtransaction`, v7
included. `CallArg::Transaction`
logs the verbosity asked.

Where zcashd and zebra legitimately differ the mock has a `NodeFacts` switch
and the contract accepts both. `NodeFacts::chainwork = false` answers
chain work as zebra does: never. `NodeFacts::standard_fee = false` refuses
`get_standard_fee` (`Unsupported`), as zcashd has no such method. `get_chain_tips` is refused (`Unsupported`)
as zebra refuses it; `NodeFacts::chain_tips = true` answers as zcashd does,
and the contract accepts both. Subtree roots are answered for all three
pools, as zebra does; `NodeFacts::subtree_pools` without Ironwood refuses it
as zcashd does (`PoolUnavailable`). `get_address_txids` reads its range as
zebrad does: bounds clamp to the tip, an end of 0 is the tip, then an
inverted range is `InvalidRange`.

The node-state ports answer as zebrad computes them, not from a configured
value: `get_network_sol_ps` is the window's work over the seconds it spans, at
the height asked; `get_mining_info` reports that rate with the last block's
size and non-coinbase count and no difficulty; `get_node_info` always carries
`errors_timestamp`; `get_tx_out` carries the creating transaction's version
and a `scriptPubKey` from `zaino_encoding::script_pub_key`. `get_difficulty` is
zebrad's `getdifficulty`: the next block's expected difficulty against the
limit (regtest never retargets, so 1.0); `get_standard_fee` is ZIP 317's
marginal fee for the block after the tip; `get_block_subsidy` answers the
schedule's subsidy at any height, split as zebrad's `getblocksubsidy` (miner,
founders, lockbox streams; Zakura's FDLDF lockbox after the deferred one).
The mempool lists its txids ascending as displayed, each entered at the
tip's time. Its verbose listing is zebrad's: each transaction's size and fee
(a v7 transaction's stated one), the mempool transactions it spends from,
and its figures summed with those of the mempool transactions spending from
it. `get_transaction` on a transaction built without bytes is a
fault, never empty bytes. A side-chain block's verbose `getblock` has no
supply and no pools, as zebrad's. `nsm_value_balance` is reported at every
height, as zebrad does: six tenths of each block's fees from NU7
(ZIP 235) and each v7 transaction's NSM delta, monitored from the block
before NU7, with no reissuance. From NU8 the pools count PQ coins as
transparent value and the deferred lockbox's deposits under `lockbox`. The
`fdldf` pool is listed after the others at every height, empty before NU8,
as zebrad 8 and Zakura list it.

The address ports hold PQ coins under their canonical lookup addresses, as
the validators' drafts do: a PQ coin has no script (its UTXO carries its PQ
lock), shares its transaction's outpoint index space with the legacy
outputs, and is absent from `get_tx_out`. `get_address_deltas`,
`get_spent_info` and `get_block_deltas`, which no validator serves, answer
for PQ coins as Zaino's own indexes do: a PQ spend is indexed by its place
among the PQ inputs, and `get_spent_info` names that list. At one index a
credit leads a debit and a legacy input a PQ input.
`contract::pq_address_index(source, spent, held)` checks all of it for one
spent and one unspent PQ lookup address.
