# `zaino-source` — usage

The driven ports: one trait per question a consumer can ask about the chain,
declared in domain vocabulary, with per-question errors.

## Asking a question

Each port is a single-method trait. Consumers name exactly what they need:

```rust
use zaino_source::{GetBlock, GetChainTip};

async fn sync_one<V: GetBlock + GetChainTip>(validator: &V) -> Result<(), MyError> {
    let (_hash, tip) = validator.get_chain_tip().await?;
    let block = validator.get_block(tip).await?;
    // ...
}
```

A bound is a statement of dependency, and a short one is a design signal. If a
function needs eleven ports, it is probably doing eleven things.

Some questions exist in a height-addressed and a hash-addressed form, each as
its own port (`GetTreestate` / `GetTreestateByHash`, `GetCommitmentTreeRoots` /
`GetCommitmentTreeRootsByHeight`). A height names a best-chain position that a
reorg can reassign, so a height-addressed answer that will be paired with other
reads names the block it describes: `get_commitment_tree_roots_by_height`
returns the answering block's hash alongside the roots, and the consumer
compares it against the block it holds before combining the two.

A port returns what the validator returns and composes nothing: the getblock
ports (`get_block_verbose`, `get_block_verbose_by_hash`) take the
`BlockVerbosity` and answer the validator's whole `getblock`. A validator
that does not serve the verbosity asked (Zakura has no verbosity 3) answers
`GetBlockVerboseError::VerbosityRefused`, not a missing block.

`get_compact_block(height, pools)` answers the complete compact block: the
block's compact data and its cumulative tree sizes, as one answer about one
block, so a consumer filling a range makes one read per block. The source
applies `pools`, as the store and the chain head apply it in their own reads:
a pool it leaves out is cleared from every transaction, every transaction is
kept, and the tree sizes are never filtered. An adapter that needs two
validator calls to answer (the JSON-RPC adapter: `getblock` verbosity 0 and 1)
issues them together and refuses replies that name different blocks.

## The error model, which is the point

```rust
pub enum QueryError<E, N = NonDomainError> {
    Domain(E),        // the validator answered, and this is the answer
    NonDomain(N),     // it did not yield a domain answer (unreachable/timeout/parse/…)
}
```

This distinction is **load-bearing, not cosmetic**:

- `Domain(E)` is returned to the caller immediately. It is not retried, because
  asking again produces the same answer.
- `NonDomain(N)` is retried by [`ValidatorClient`](#validatorclient) according to its
  `FailureMode`, and escalated by consumers when retries are exhausted.

Getting this backwards has a specific, observed failure mode: an adapter that
reported "no block at that height" as a `NonDomain` error stalled the ChainIndex
sync loop against a *healthy* validator, because the sync loop asks that
question on every iteration and the retry ladder treated each answer as an
outage.

**When implementing an adapter method, decide explicitly which one you are
returning.** If the validator replied at all, it is almost certainly `Domain`.

The non-domain payload `N` is the adapter's **own** error type, declared through
the `ValidatorSource` contract:

```rust
pub trait ValidatorSource: Send + Sync {
    // Maps deterministically into the seam `NonDomainError`. An adapter with no
    // distinct vocabulary sets `type NonDomain = NonDomainError` (identity).
    type NonDomain: std::error::Error + Send + Sync + 'static + Into<NonDomainError>;
}
```

Every `OneShot*` port has `ValidatorSource` as a supertrait and returns
`QueryError<E, Self::NonDomain>`. `ValidatorClient::with_retry` erases `N` to the
seam once, so the consumer-facing `SourceError<E>` is unchanged — the parameter
never reaches consumers. The seam `NonDomainError` carries a machine-readable kind:

```rust
pub enum FailureMode {
    Connection, Timeout, HttpStatus(u16), RpcError(i64), Parse, InvalidSourceData, Auth,
}
```

`RpcError(i64)` is what lets a legacy full-node legacy code survive from the validator to
the served response.

## Domain errors name answers, not failures

A port's error enum enumerates what that question can be answered with:

```rust
GetBlockError::HeightNotFound(Height)
SendRawTransactionError::{ Malformed, Rejected, RejectedByPolicy, AlreadyInChain } // −22, −25, −26, −27
GetSpentInfoError::{ NotSpent, Unsupported }
GetStandardFeeError::Unsupported             // validator lacks getstandardfee
GetAddressTxidsError::TooManyResults { limit } // over MAX_ADDRESS_QUERY_RESULTS
```

`MAX_ADDRESS_QUERY_RESULTS` (100,000) is zebrad 7's address-query row cap; an
adapter reading the index directly enforces it, and the RPC adapter maps
zebrad's own refusal to the same `TooManyResults`. `get_address_utxos` takes
a `UtxoPage` (zebrad's `startHeight` and `maxEntries`): outputs created at or
above the start, at most `maxEntries` of them, else refused past the cap.
`UtxoPage::new` refuses a `maxEntries` above the cap, and every implementor
applies `UtxoPage::select`, so the page is the same from any source.

Write the variant that says what happened. A generic `NotFound` on every port
throws away the thing the caller needs to act on — and, at the serving
boundary, the thing that decides which the legacy full node error code the client sees.

A parameter is typed the same way. `GetNetworkSolPs` takes a
`SolutionRateWindow` (`Default`, `DifficultyAveraging`, `Blocks(n)`) rather
than an optional count, because `getnetworksolps` reads an absent count and a
non-positive one differently; `from_rpc` / `to_rpc` hold that rule.
`GetChainTips` answers `Unsupported` where the validator has no such method.

## Two port layers: `OneShot*` and the canonical resilient ports

Every question exists as **two** ports:

- `OneShotGetBlock`, `OneShotGetChainTip`, … — the **single-attempt** contract,
  returning `QueryError`. Adapters implement these. One attempt, no retry
  awareness.
- `GetBlock`, `GetChainTip`, … — the **canonical** (unqualified) resilient
  ports, returning `SourceError` (whose `Unavailable` variant is "retried and
  gave up"). Consumers bind these.

The resilient port is the default name because resilience is the default: a
consumer that writes `S: GetBlock` gets a source that has already handled
transience, and knows so from the type. To reach the single-attempt contract you
have to name the awkward `OneShot*` — which is exactly what an adapter author (or
a legacy raw consumer still to be migrated) does, and no one else.

The resilient ports are **sealed**: the only implementor is `ValidatorClient<V>`, so a
value satisfying a canonical port has provably been through the retry ladder — a
consumer cannot hand-roll a type that claims resilience without retrying.

## `ValidatorClient`

Wraps an adapter and implements the canonical resilient ports for it — one per
`OneShot*` port the adapter provides. The port impls and the
`QueryError -> SourceError` translation are generated by
[`#[resilient_port]`](../zaino-source-macros) on each `OneShot*` trait, so the
retry ladder lives in exactly one place (`ValidatorClient::with_retry`).

```rust
use zaino_source::{GetBlock, ValidatorClient, RetryPolicy}; // GetBlock == the resilient port

let source = ValidatorClient::new(adapter, RetryPolicy::default());
let block = source.get_block(height).await?; // -> SourceError<GetBlockError>
```

Retryable: `Connection`, `Timeout`, `Busy`, `HttpStatus(>= 500)`, and exactly
one RPC code, `-28` (in warmup): the node is up and starting. Every other code
is the validator's considered reply. That includes `-1`, which zebrad and
zakura answer for any failure of a request, invalid parameters among them; it
is not a busy signal.

`FailureMode::Busy` is the validator declining for now: HTTP 429 (zebrad and
zakura past 100 requests in flight) or HTTP 503. The transport has already
asked again before reporting it.

Subscriptions (`SubscribeBlocks`, `SubscribeChainTip`) are forwarded unchanged:
they are synchronous and return `Option<Receiver>`, not `Result`, so there is
nothing to retry — transience is retried on the query ports a wake triggers.
`SendRawTransaction` has **no** resilient port: retrying a non-idempotent send
risks a double-submit, so its canonical name is reserved for a send that is safe
to retry.

## Capability is structural

An adapter implements only the ports it can answer.
`zaino-source-zebra`'s read-state adapter does not implement the mempool traits, because a
read-state service has no mempool — so routing a mempool query to it is a
compile error rather than a runtime panic. Do not add a port impl that
`unimplemented!()`s; leave it out and let the type system carry the fact.

## The mempool ports, and why there are four of them

`GetMempoolTxids`, `GetMempoolMetadata`, `GetRawMempoolTransaction` and
`GetMempoolSourceTip` look like they could be one trait, or could reuse ports
that already exist. They cannot, and each split is load-bearing:

- **`GetMempoolMetadata` is separate from `GetMempoolTxids`** because the txid
  listing is cheap and the verbose listing is a whole-mempool walk. A consumer
  polls the first every tick and reaches for the second only when the diff shows
  additions. Folding them would make every poll pay the walk.
- **`GetMempoolVerbose` is the same call read whole**
  (`rpc::MempoolEntryVerbose`: size, fees, entry time and height, dependency
  and descendant figures), for serving `getrawmempool true` to a client. The
  mempool itself does not use it: it needs two fields, and parsing the rest
  on every refresh would bind it to their shape.
- **`GetRawMempoolTransaction` is separate from `GetTransaction`** because
  `GetTransaction` may be routed to a state database that has no mempool. Bytes
  assembled from one source against a listing from another are not a mempool.
  `get_transaction(txid, verbosity)` is `getrawtransaction` itself:
  `TransactionVerbosity::Raw` answers `TransactionAnswer::Raw` (the bytes),
  `Object` the validator's `TransactionVerbose`, whose `location()` is its
  placement: a best-chain height, a side-chain block (no height, no
  confirmations) or the mempool (no block).
- **`GetMempoolSourceTip` is separate from `GetChainTip`** for the same reason,
  and this is the subtle one. `GetChainTip` is free to answer from whichever
  transport is fastest, and `ZebraValidator` prefers the state database. But a
  mempool consumer tags each published set with the tip it was *read against*,
  so a later reader can judge the set's coherence without re-reading it. That
  comparison is only sound when the tag and the set come from one source: a tip
  from the database against a listing from JSON-RPC can differ by a block for
  reasons that have nothing to do with the mempool, and the consumer reads the
  difference as a real tip change.

So an adapter must route all four to the same transport, even where a cheaper
answer exists elsewhere. `ZebraValidator` does: they sit in the JSON-RPC-only
section of `routing.rs`, and `GetMempoolSourceTip` deliberately does not use the
`fast_or_slow!` macro its `GetChainTip` neighbour does.

The listing caps live in the adapter (`zaino-source-zcash-rpc`'s
`MAX_MEMPOOL_LISTING_ENTRIES`), checked on the declared entry count before any
entry is decoded. That bounds the parse's peak allocation *and* stops an
oversized listing from driving a million raw-transaction fetches upstream.

### Their error models differ, and the single-source rule is why

The two listing methods carry `Unavailable` — *this validator does not expose a
mempool*, produced from `-32601`. It is worth distinguishing because retrying
cannot change it: a consumer should stop asking rather than re-poll a node that
will never answer.

`GetMempoolSourceTip` carries **no domain error at all** — it is typed
`QueryError<Infallible>`. This follows directly from the single-source rule
above: because the tip must come from whichever transport serves the mempool,
there is no second implementation that could observe a mempool-specific reason
for having no tip, and the JSON-RPC answer either returns one or fails at the
transport level. Nothing is left to name.

That is the general rule for this crate. **A domain variant earns its place by
being producible by some adapter, not by being plausible.** `GetChainTipError::
NotReady` is producible — `GetChainTip` may be answered from the state database,
and the ReadState adapter reports "no tip yet" as an answer. A variant one
transport cannot see but another can is correct and should stay. A variant *no*
transport can produce is worse than absent: it tells a consumer to handle a case
that cannot arise, and reads as though the condition were being reported when it
is not. When a method has no such case, type it `Infallible` and say why.

## Consumer aliases go in the consumer

A crate that needs many ports declares its own supertrait alias, **in its own
crate**, with a blanket impl:

```rust
// in zaino-state, not here
pub trait ChainIndexSourcePorts: GetBlock + GetChainTip + /* ... */ {}
impl<T> ChainIndexSourcePorts for T where T: GetBlock + GetChainTip + /* ... */ {}
```

An alias states a requirement of its consumer, not a capability of this crate.
`zaino-source` should not have to know who its consumers are.

## Start-up and liveness

`first_chain_tip(&source, |refusal| ..)` is the one wait for a fresh
validator's first block. A validator that answers but refuses the question is
waited on for five minutes at most; one that cannot be reached or
authenticated to fails at once.

`SourceLifecycle::failure()` says why a source can no longer be relied on once
its own background work has stopped (zebra's state syncer), `None` while it
runs. A source that owns no background work inherits `None`. The service
reports it as the `validator source` component, as a failure a restart may
clear: the work belongs to a connection, and connecting again starts it anew.
## Testing

A fake validator for consumers' tests is `zaino-source-mock`'s `MockChain`
(D-87); this crate ships none. Its own tests run on a scripted `#[cfg(test)]`
source: every generated resilient port is tested through `ValidatorClient`
(retried, delegated with its arguments, its failure translated), and
`PolledChainTip` on paused time. Never feature-gate a test of code that
always exists: a feature nothing enables means it silently never runs.

## Related

- `zaino-primitives` — the vocabulary these ports speak.
- `zaino-source-zebra` — the composite that routes questions to transports.
