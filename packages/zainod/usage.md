# `zainod` — usage

The binary and `zainodlib`: the daemon that runs `zaino-service` over one
validator source and serves it over gRPC and JSON-RPC. `zainod` is the one
crate that names source adapters; everything below it is built on ports. It
names no zebra crate or type itself: zebra's code (the read-state service
among it) is linked through the `zaino-source-zebra` adapter.

The finalised seam is `zaino_consensus::MAX_NONFINALISED_DEPTH` (1,001)
blocks below the tip. The test-only cargo feature `fast-test-seam` makes it
100, for tests that need a seam without a thousand-block chain.

## The CLI

```text
zainod generate-config [--output FILE]   # write the commented default config: every setting
zainod start [--config FILE]             # start the daemon
zainod --version                         # zainod 0.12.0+git.1a2b3c4d5
```

The version carries the first nine characters of the commit built. A build
with no repository and no `ZAINO_GIT_COMMIT_ID` prints the version alone.

Without `--config` / `--output` the path is
`$XDG_CONFIG_HOME/zaino/zainod.toml`, else `$HOME/.config/zaino/zainod.toml`.
[Running Zaino](../../docs/running.md) walks through a first start, the
container image and the validator's side.

## Configuration

One TOML file; every key can be set from the environment as
`ZAINO_<SECTION>__<KEY>` (credentials excepted). A key from the pre-v2 layout
is refused at startup with an error naming its replacement.

`generate-config` writes this file with every setting commented: active lines
are the defaults (Mainnet, the `zebra` validator on `127.0.0.1:8232` /
`8230`, the `lightclient` set, gRPC on `127.0.0.1:8137`), optional ones are
commented out. In brief:

```toml
network = "Mainnet"                 # the default; Mainnet | PubTestnet | ConfiguredTestnet | Regtest
donation_address = "u1…"            # optional; GetLightdInfo serves it

[validator]
kind = "zebra"                      # the default; "zebra" | "zcash_rpc"
rpc_address = "127.0.0.1:8232"
cookie_path = "/path/.cookie"       # or user + password; none sent when none set

[validator.read_state]              # kind = "zebra" only; both keys required
state_path = "/var/lib/zebra"
grpc_address = "127.0.0.1:8230"

[indexes]
set = "lightclient"                 # the default; lightclient | zcash_rpc | full | empty
# enable = ["history_tree"]         # adds to the set; disable = [...], delete_stale = false

[persistence]
path = "/var/cache/zaino"
write_buffer_mib = 64
# threads = 4

[ingest]                            # how hard the store's build works; every key optional
fetch_concurrency = 16              # blocks fetched from the validator at once
resolve_concurrency = 16            # blocks whose spent outputs are read at once
queue_bytes = 67108864              # bytes queued ahead of each index's writer
# writers = 4                       # absent: the store's share of the cores

[mempool]                           # every key optional
# max_cost_bytes, poll_interval_ms, metadata_min_interval_ms, max_exclude_count

[chain_head]                        # every key optional
# poll_interval_ms = 1000           # how often the tip is polled when the validator pushes none

[serve]
stream_timeout_secs = 30            # the bound on every gRPC stream
stream_channel_size = 32
block_cache_mib = 512               # memory for the compact blocks clients share; 0 keeps none

[serve.grpc]
listen_address = "127.0.0.1:8137"
# tls = { cert_path = "...", key_path = "..." }

[serve.jsonrpc]                     # absent: JSON-RPC is not served
listen_address = "127.0.0.1:8237"
# cookie_dir = "/run/zaino"         # enables cookie authentication

[admin]                             # absent: no admin listener
listen_address = "127.0.0.1:9137"
```

The two validator kinds:

| `kind` | Source | Needs |
| --- | --- | --- |
| `zebra` | zebrad's JSON-RPC plus its read-state | `[validator.read_state]` on this host |
| `zcash_rpc` | any zcash JSON-RPC validator | `rpc_address`; no `[validator.read_state]` |

The `zebra` kind pushes each new block: Zaino serves it, and refreshes the
mempool, within milliseconds of zebrad's state holding it. The `zcash_rpc`
kind cannot push, so Zaino polls the validator's tip every
`[chain_head] poll_interval_ms` (default 1,000; one request a poll). A test
harness on regtest may set it as low as it likes; zero is refused.

A `[validator]` table carries its own `[validator.read_state]` or has none:
the default's is not inherited. So `kind = "zcash_rpc"` is that line with the
table removed, and a `[validator]` table that sets neither is refused.

A zebrad reached as `zcash_rpc` is served as a generic validator: zebrad's
own refusals (its result-cap message, its wrong-network address check) are
the `zebra` kind's.

`[indexes].set = "empty"` runs without a store: every read is the
validator's.

At startup, for either kind, the validator's activation schedule is verified
against `network` before anything is indexed: on Mainnet and the public
testnet every upgrade the validator reports must activate where the compiled
parameters say; on regtest and on a configured testnet the validator's
schedule is adopted; a consensus branch this build does not know is refused
when it is in force.

`network = "ConfiguredTestnet"` serves a test network that shares the public
testnet's genesis and addresses but has its own activation schedule. It needs
`validator.kind = "zcash_rpc"`, and keeps its own store directory
(`configured-testnet`). The public testnet's NU8 height is ZIP 280's
(4,726,000), as the zebra crates compile it; both validator kinds serve an
NU8 chain.

## Serving

### gRPC limits

`[serve.grpc.limits]`, every key optional, bounds what one client connection
holds open (AP-02):

| Key | Default | Effect |
| --- | --- | --- |
| `concurrency_limit_per_connection` | 32 | requests served at once; the rest wait |
| `max_concurrent_streams` | 64 | HTTP/2 streams open at once; a further stream waits until one ends |
| `keepalive_interval_secs` | 60 | how often an idle connection is pinged |
| `keepalive_timeout_secs` | 20 | an unanswered ping closes the connection |
| `shutdown_timeout_secs` | 5 | how long a graceful shutdown waits for open requests |

An excess request queues on its connection rather than allocating, so a
client opening many streams slows itself, not the server.

### What a gRPC request may hold

As lightwalletd, except where noted. A refusal is `INVALID_ARGUMENT` unless
another code is named.

- A `BlockID` names its block by `hash` where it has one, else by `height`. A
  hash that is not 32 bytes is refused. Serving a block by hash is Zaino's
  own: lightwalletd refuses every hash.
- A `BlockRange` needs a start and an end. A pool named twice is read once.
- `GetBlockRangeNullifiers` ignores the transparent pools: naming no other
  pool is naming none, which is every shielded one.
- `GetTaddressTransactions` refuses a start above the end. A range above the
  tip is empty. Both are Zaino's own: lightwalletd passes the range to its
  validator, and zebrad clamps it to the tip's block, as JSON-RPC's
  `getaddresstxids` does here.
- `GetTaddressBalanceStream` takes 10,000 addresses, repeats included, then
  ends with `RESOURCE_EXHAUSTED`. Each is checked as it arrives.
- `SendTransaction` refuses an empty transaction and one larger than a block.

### Streams

- A block range has no size cap, as lightwalletd: the bound is time. A
  stream ends with `DEADLINE_EXCEEDED` once its task has run for 4 ×
  `stream_timeout_secs` (6 × for the mempool stream).
- A stream's task stops when its client disconnects. A stream still open
  when the server shuts down ends with `UNAVAILABLE`, so a cut stream is
  never read as a complete one.
- A request has 300 seconds to answer (for a stream, to start): gRPC answers
  `CANCELLED` past it, JSON-RPC an internal error.
- `GetBlockRange` and `GetBlockRangeNullifiers` are served from encoded
  frames: each block is encoded once and the bytes are shared by every
  client through `zaino-chain`'s frame cache. `[serve] block_cache_mib`
  bounds the cache's memory (default 512, least recently used evicted first).
  Clients reading the same blocks share them; once they are spread over more
  blocks than the cache holds, each range is read and encoded for its own
  client, so a server with many wallets syncing from different heights
  serves more with a larger cache.

### GetLightdInfo

`saplingActivationHeight` is the validator's. A validator whose upgrade
schedule has no Sapling activation is refused with `INTERNAL`; the height is
never reported as 0. `upgradeName` and `upgradeHeight` are empty and 0 when
no upgrade is pending, as the protocol defines. `pqTransparentSupport` and
`pqCompactSupport` are true: the address methods take PQ lookup addresses
and the compact methods serve `pqVin` and `pqVout`
([NU8](../../docs/rpc_api.md#nu8-v7-transactions-and-pq-transparent-coins)).

`zcashdBuild` and `zcashdSubversion` are the validator's, read with its
`getinfo` on every call, so a validator upgraded while zainod runs is
reported as it now is. The call fails when the validator does not answer;
an earlier build is never reported in its place.

`version`, `gitCommit`, `branch`, `buildDate` and `buildUser` describe this
build. `buildDate` is in seconds since the Unix epoch: `SOURCE_DATE_EPOCH`
when the build sets it, else `ZAINO_GIT_COMMIT_DATE`, else the time of the
commit built. It is not the time of compilation, so the same commit always
reports the same date.

### Block headers

`zaino.lightclient.v1.LightClientService/GetBlockHeaders` takes the
lightwalletd `BlockRange` and streams `{ height, hash, header }`, the header
being the block's full serialized header. It follows `GetBlockRange`'s rules
exactly: a start above the end is served descending, and a range past the
tip is served to the tip and then refused naming the first missing height. A
header Zaino holds (the store's headers index, the chain head's window) is
served from Zaino; the validator is asked only for a height Zaino does not
hold.

```console
grpcurl -plaintext -import-path packages/zaino-proto/proto \
  -proto light_client.proto \
  -d '{"start":{"height":100},"end":{"height":110}}' \
  127.0.0.1:8137 zaino.lightclient.v1.LightClientService/GetBlockHeaders
```

### History proofs

`zaino.lightclient.v1.LightClientService/GetHistoryProof` takes
`{ block, tip }` (lightwalletd `BlockID`s; an unset `tip` is the latest) and
answers the ZIP 221 proof that `block` is in the chain `tip`'s header
commits to: the epoch's branch id, the tip, the tree's length, the block's
leaf, its sibling at each level up to its peak, and the tree's peaks. A
client combines the leaf with the path, checks the result is one of the
peaks, bags the peaks into the root and compares it with the
`hashChainHistoryRoot` its tip header commits to (from NU5, through
`hashBlockCommitments`).

- The tree is the one the tip's header commits to: the tip's epoch,
  through the block before the tip. So the block must be below the tip and
  in the same epoch (network upgrade); a tip within the block's own epoch
  proves an older block.
- `NOT_FOUND`: the block or the tip is not on the best chain.
  `INVALID_ARGUMENT`: the block is not below the tip, is in an earlier epoch,
  or the tip's header commits to no tree (before Heartwood).
  `UNIMPLEMENTED`: the `history_tree` index is not enabled (it is part of
  the `full` set).

### Indexed-tip subscription

`zaino.index.v1.IndexedTipService/SubscribeIndexedTips` is a server-streaming
RPC with an empty request. It emits the tip the service reads from as
`{ height, hash }`.

- The first item is the current tip, even if no block is mined after the
  client connects.
- Later items report tip changes, including same-height reorgs. A slow
  reader skips to the newest tip.
- This is not a durability notification: recent tips live in the chain
  head's in-memory window.

```console
grpcurl -plaintext -max-time 30 \
  -import-path packages/zaino-proto/proto \
  -proto indexed_tip.proto \
  127.0.0.1:8137 \
  zaino.index.v1.IndexedTipService/SubscribeIndexedTips
```

### JSON-RPC

Parameters, results and error codes follow zebrad v8; the shapes are Zaino's
own types, pinned to JSON captured from zebra-rpc. What a chain past NU8
adds (PQ lookup addresses in every address method, `pqvin`/`pqvout`,
`valuePoolDeltas`, the coinbase bundle, `pqinputs`/`pqoutputs`, `inputList`)
is in [the RPC guide](../../docs/rpc_api.md#nu8-v7-transactions-and-pq-transparent-coins). Requests may be JSON-RPC
2.0, lightwalletd's `"jsonrpc": "1.0"` or bitcoind's keyless form, and are
answered in kind.

| Failure | Code |
| --- | --- |
| a malformed or out-of-range parameter; a block not found by height | −8 |
| a bad address, txid or block hash; a block not found by hash; an unspent output for `getspentinfo` | −5 |
| bytes that are not a transaction | −22 |
| a submission the validator refuses | the validator's own (−25, −26, −27) |
| a method this deployment or its validator does not answer | −32601 |
| parameters jsonrpsee cannot decode; a start above an end; a `getblockhash` index past the tip | −1 (zcashd's code for invalid parameters), as zebrad |
| the validator answered with an error object of its own | the validator's code and message |
| a validator read got no answer, or Zaino failed | −32603 |

A validator read that got no answer is worded the same over JSON-RPC and gRPC:
how it failed, then the cause. It is one of "validator unreachable",
"validator did not answer in time", "validator busy", "validator refused
Zaino's credentials" and "validator read failed". gRPC puts lightwalletd's
prefix before it and answers a busy validator `UNAVAILABLE`, the rest
`INTERNAL`. The validator's address is never in the text.

`getblockchaininfo.chainwork` is the best block's cumulative work as zcashd's
64 hex digits: Zaino's own where it holds the block, else the validator's;
the key is absent when neither is known. `getblockchaininfo.valuePools` is
exactly the validator's list: every pool it reports, under its names and in
its order, and none it does not. `nsmValueBalance` (zebrad 7.2.0 and later),
in `getblockchaininfo` and verbose `getblock`, is the validator's entry and
is absent when the validator reports none; so is Zakura's signed
`nsmValueBalanceZat` in `getblockchaininfo`. So is `shieldedPoolFreezes`, the
shielded pools an operator has had zebrad 8.0.0 freeze and from what height.
`getblocksubsidy.fundingstreams` is always present, an empty list when no
direct stream is active: from NU8 on Mainnet. A `getblock` verbosity the
validator refuses is −8 `invalid verbosity value`, as the validator words it.

`getrawmempool` lists Zaino's own mempool; `getrawmempool true` is the
validator's verbose listing of its own, which can be a moment ahead of or
behind it.

`getrawtransaction` is the validator's answer at either verbosity for a
transaction Zaino's state knows: mined on the best chain, in a side-chain
block (verbose: `height` −1, `confirmations` 0, as zebrad) or listed in the
mempool (verbose: no block fields). A transaction Zaino knows nothing of is
−5 whatever the validator holds. With `blockhash`, Zaino checks the
transaction is in that block and then asks the validator by txid alone: the
answer is refused (−5) unless Zaino places it there, but a transaction mined
in several blocks is described by the validator's choice of block.

With `cookie_dir` set the server writes `<cookie_dir>/.cookie`
(`__cookie__:<secret>`, owner-only) and requires it as the Basic password.

## The library handle

`zainodlib::indexer::launch(config, Listeners)` starts the daemon in-process
and returns its task and a `ServiceHandle` (`wait_until_local`, `store_tip`,
`is_caught_up`). `Listeners` carries optional pre-bound sockets, so a caller
can bind port 0 and hand the open socket over.

`launch` listens for SIGTERM and ctrl-c from its first step. A request while
it is still starting ends it with `IndexerError::Interrupted`, the store
flushed if already open; once serving, the returned task closes the servers,
flushes the store and resolves `Ok(())`.

## Memory

Give `zainod` 16 GiB. It uses about 2 GiB at the Testnet tip, and used at most
4.5 GiB following 8,000 busy Testnet blocks at 20 a second. The chain head
holds the last 1,011 blocks and their index rows in memory, 13 to 15 MiB for a
block as full as consensus allows, so hours of nothing but full blocks could
need more. `zainod` warns at start-up where the machine, or the container's limit,
is less. `process_resident_memory_bytes` on `/metrics` is what it holds.

The binary allocates through mimalloc alone, its C++ (RocksDB, which the
`zebra` kind reads zebrad's state through) included. Freed memory goes back to
the system within milliseconds. A program that embeds the library
(`indexer::launch`) brings its own allocator.

## Failure: retry, restart or exit

Zaino never waits without end and never serves through a failed component.

| What fails | What Zaino does |
| --- | --- |
| The validator answers no chain tip at start-up | waits five minutes, then exits with the cause |
| zebra's state does not reach, or stops advancing toward, the validator's tip | exits after five minutes without progress |
| zebra's state syncer ends before the state is synced, at start-up | starts it again (waits of 5 seconds, doubling to 60) for five minutes, then exits with how often it ended and why |
| zebra's state syncer ends later | `validator source` is `Critical` with why it ended (its panic message); Zaino restarts, which starts a new syncer |
| The validator is at its limit of requests (zebrad and zakura answer HTTP 429 past 100 in flight), or answers 503 | Zaino keeps at most 64 in flight itself; a 429 caused by the validator's other clients is retried five times, 500 ms apart, then the read fails as "validator busy" (`UNAVAILABLE` over gRPC, −32603 over JSON-RPC) |
| The configuration cannot run as written (an index set that cannot be built, for one) | exits before connecting, naming the key and what to change |
| A component's task panics or stops | exits with that component's cause |
| The store fails to build for a fault of its own, or cannot write its record | exits with the cause |
| The validator stops answering (chain head, store build, mempool) | each retries with a bound; once one gives up, Zaino restarts |
| The admin endpoint stops | exits |
| The store does not flush at shutdown | exits with an error, not success |

A restart waits 5 seconds, doubling to 60, and is tried five times in a row at
most; a run that held for ten minutes starts a new count. Past that, or when
any failed component's fault is Zaino's own, `zainod` exits non-zero and the
last log line names every failed component and its cause.

## The admin listener

Own thread + current-thread runtime (a probe on the saturated serving runtime measures its queue; a
timed-out liveness probe kills the pod). It starts when `[admin]` is set.

| Path       | Feature      | Answers                                | `503` when                   |
| ---------- | ------------ | -------------------------------------- | ---------------------------- |
| `/livez`   | `health`     | indexer loop still running             | no heartbeat for 30s         |
| `/readyz`  | `health`     | every component and index, as JSON     | the daemon is not answering requests |
| `/metrics` | `prometheus` | Prometheus exposition: quantities only | never (render panic → `500`) |

- `health` is a default feature; `prometheus` is not, and turns `health` on.
  A build without `prometheus` answers `/metrics` with `404`.
- A library user who sets `default-features = false` compiles no listener;
  a configured `[admin]` is then logged as a warning and ignored.
- Heartbeat and readiness republished by the indexer loop every 100ms
- `/livez` answers `200` from the moment the listener starts until the loop
  has gone 30 seconds without a heartbeat: it finds a daemon that is stuck,
  not one that is still starting. A daemon that cannot start exits.

### `/readyz`

`200` while the daemon answers requests: the chain head, the mempool and its
coherence layer, the gRPC server and (when configured) the JSON-RPC server
are `Ready` and neither `Critical` nor `Offline`, and the store and its
background sync have not failed. A store that is still building does not
make the daemon unready: the validator answers meanwhile. `503` otherwise,
and until the loop first reports. The body is the same either way:

```json
{
  "ready": true,
  "local": false,
  "components": [
    { "name": "Mempool", "lifecycle": "Ready", "health": "Healthy", "reason": null }
  ],
  "indexes": [
    { "name": "txid_location", "state": "building", "height": 1200000 }
  ]
}
```

| Field | Values |
| --- | --- |
| `local` | whether every answer is Zaino's own yet (nothing still building) |
| `components[].lifecycle` | `Offline`, `Spawning`, `Syncing`, `Ready`, `Closing` |
| `components[].health` | `Healthy`, `Recoverable`, `Critical`, `Offline` |
| `indexes[].state` | `absent` (not enabled), `building`, `built`; `height` is how far it serves |

## Quantities on `/metrics`, modes on `/readyz`

- Metric = a quantity (count, height, duration, size)
- Mode as a gauge (`0 none, 1 read-only, 2 full`) → averaged, `rate()`d, thresholded: meaningless,
  never an error

## Metric names

- Declared by the emitting crate's `metric_names` module: `const` names + `COUNTERS` / `GAUGES` /
  `HISTOGRAMS` (`# HELP`) tables
- `zainod` registers them and owns bucket ladders; a histogram without one fails `metrics::init`
  (would scrape as a summary)
- `metrics::init` binds the admin listener before it installs the recorder, and a bind failure
  fails startup: a recorder with no listener would record samples that nothing drains
