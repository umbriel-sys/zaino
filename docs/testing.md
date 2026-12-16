# Testing

Zaino has two kinds of tests, run by two different commands:

- **Unit tests** — the unit and crate-level integration tests of the
  `packages/*` crates (the root workspace). They run against the shared fake
  validator (`zaino-source-mock`), need no live validator, and run on your
  host with a plain `cargo nextest run`. CI runs these.
- **Live tests** — tests that stand up a real `zebrad` and an in-process
  `zainod`, with an in-process librustzcash wallet for the `e2e` partition,
  and exercise the assembled, running system. They live in the standalone
  `live-tests/` workspace. CI does not run them on pull requests: run them
  locally, or start the `Live tests` workflow by hand.

## Quick start

```sh
# Production crates, from the repo root.
cargo nextest run

cd live-tests
cargo nextest run                        # both live partitions
cargo nextest run -p clientless          # no wallet
cargo nextest run -E 'test(/seam/)'      # a filter
```

## The test sets

| Set          | Where it runs          | What it covers                                                                                                                                                      |
| ------------ | ---------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `packages/*` | host (`cargo nextest`) | The production crates. No live validator — but *not* network-free: e.g. `zainod`'s gRPC regression tests bind a loopback socket and stand up a tonic server. |
| `clientless` | host, `live-tests/`    | Drives `zainod` over its gRPC and JSON-RPC surfaces against a live `zebrad`, with no wallet — fetch-vs-state backend parity, validator-vs-Zaino oracle checks, reorgs. |
| `e2e`        | host, `live-tests/`    | A librustzcash wallet drives `zainod` end to end — a wallet's full-stack view of the indexer.                                                                       |
| `zakura`     | host, `live-tests/`, by hand | `zainod` over a Zakura regtest that crosses NU8: v7 coinbases, a PQ coin funded and spent by the crate's own signer, every answer compared with the node's, a reorg across a v7 block, a restart. See [NU8 on Zakura](#nu8-on-zakura). |

### What full blocks cost

```sh
cargo nextest run --release -p zaino-chain-head-service --all-features \
  --run-ignored only --no-capture -j 1 -E 'test(a_window_of_full_blocks)'
```

Run by hand before a release, alone, on Linux: a window of blocks as full as
consensus allows, of the smallest transactions and of address outputs. It
prints the memory a block holds and the slowest block and reorg, and fails
past half the block interval. It measures 40 blocks; `FULL_BLOCKS=1011` sets a
whole window. A block over 15 MiB changes what `zainod` says of its memory (`packages/zainod/src/host.rs`, `usage.md`).

### What a stretch of real blocks costs

`tools/replay` puts a moving tip in front of a synced node, so `zainod`
follows blocks already mined, at any rate. Run it by hand before a release
that changes the chain head: its [README](../tools/replay/README.md) has the
steps and the figures measured on 8,000 busy Testnet blocks.

## What the live suite needs

| Need     | Found via                 | Requirement                                                                                                     |
| -------- | ------------------------- | --------------------------------------------------------------------------------------------------------------- |
| `zebrad` | `ZEBRAD_BIN`, else `PATH` | At least `zaino_testutils::ZEBRAD_MIN_VERSION` (8.0.0; its release candidates are refused): the release whose crates zaino links. A release build; a debug zebrad proves shielded coinbase ten times slower. |

The harness launches `zebrad` on OS-assigned loopback ports, reads the ports
from its log, and kills it when the test ends. Logs live in the per-test
temporary run directory and are quoted in any launch error. The live
workspace optimises its dependencies even in a dev build
(`[profile.dev.package."*"]`), since the suite's time is spent in zainod and
the wallet, not in the test code.

## The fixture

Every test starts from a cached fixture rather than mining its own chain.
`ChainCache::ensure()` builds `live-tests/.cache/main-<key>/` once, in two to
three minutes: a 2,200-block NU7 regtest chain whose faucet and recipient hold
funds in every pool, with transactions recorded deep in the finalised band,
across the 1,001-block seam and at the tip; zainod's database at the same
tip; both wallet databases; and two competing heads (`head-a` as a state
directory, `head-b` as raw blocks) for reorg tests. `manifest.toml` names
every transaction, address and balance, and tests assert those facts instead
of recreating them. Tests that cross an activation use a small boundary
fixture of their own.

`<key>` hashes the builder recipe, the zebrad version, the indexer database
format and the fixture, so any of those changing rebuilds. Builds are
serialised through a file lock and land by rename. The builder runs as the
first test of the suite (`build_chain_cache`, a nextest priority), so a cold
run pays for it once. `ZAINO_CHAIN_CACHE` moves the cache root.

## Public networks

`ZebradConfig::public(Network::Testnet | Network::Mainnet)` launches `zebrad` on
an existing state directory (`ZEBRA_STATE_DIR`, else `~/.cache/zebra`) with no
mining. No test uses it yet; it is the entry point for sync and parity tests
against a real chain, which are opt-in by that variable.

## NU8

On zebrad, `clientless/tests/nu8.rs` is part of the suite and its workflow:
a regtest crosses NU8 at 106, a PQ coin is funded and spent, and every answer
is compared with zebrad's on both backends. It also covers a PQ coin spent
before it is mined, coinbases paying a PQ address and Ironwood, the
light-wallet methods, funds removed from circulation (ZIP 233), a reorg and a
restart. `light_client.rs` recomputes a v7 block's header commitment from a
`GetHistoryProof`.

The same flow, with a reorg and an indexer restart, runs against a second
validator: a `zakurad` binary (1.10.0 or later), found at `ZAKURAD_BIN` or on
`PATH`. Zaino links no Zakura crate; the binary is only run.

```sh
ZAKURAD_BIN=/path/to/zakurad makers live-zakura
```

No workflow runs this, and `makers live-suite` and the live workflow exclude
the crate, so the suite needs no `zakurad`. The harness (`Zakurad`) runs a
regtest whose schedule both validators accept: NU6 below NU6.1, a deferred
lockbox stream from NU6, an FDLDF stream from NU8, the NU6.1 lockbox
disbursement Zakura requires, and coinbases paid to the `OP_TRUE` P2SH
address, which a transaction spends without a signature. The tests start
from a cached 104-block chain (`chain_state`, keyed by the validator's name
and version) and mine across NU8 at 106.

The `zakura` crate's signer, which the zebrad test uses too, builds v7
transactions with `zaino-encoding`'s encoder and signs PQ inputs with the
published `zpq-blake2-160` crate, pinned to the release Zakura and zebrad
both use. `pq-sign` is the same signer on the command line, for a
run by hand against any regtest node whose coinbases pay the `OP_TRUE`
address:

```sh
cargo run -p zakura --bin pq-sign -- address 1
cargo run -p zakura --bin pq-sign -- fund 1 <txid> <index> <coin zatoshis> <pq zatoshis>
cargo run -p zakura --bin pq-sign -- spend 1 <txid> <index> <coin zatoshis>
```

A spend signed here is valid on Zakura 1.10.0 and zebrad 8.0.0: both
sign under ZIP 273's fixed context.

## Parallelism

`live-tests/.config/nextest.toml` runs eight tests at a time; each test
restores a `zebrad` and an indexer, so the bound is memory (about 1.5 GB per
test) and proving CPU rather than cores. The rule is the smaller of half the
cores and memory divided by 1.5 GB. Measured on a 16-core, 61 GB host: 4
threads 24 min, 8 threads 11 min, 16 threads 9 min with most tests past the
slow mark. On a smaller machine lower it with `--test-threads`.
