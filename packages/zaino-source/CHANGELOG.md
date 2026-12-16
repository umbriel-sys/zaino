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

## [0.5.0] - 2026-12-16
### Changed
- New port `GetMempoolVerbose` (`OneShotGetMempoolVerbose`): the validator's verbose mempool listing read whole, with `GetMempoolVerboseError`.
  _Migration:_ Implement `OneShotGetMempoolVerbose` on a source handed to `zaino-service`.
- `GetBlockVerboseError::VerbosityRefused`: the validator does not serve the verbosity asked (Zakura has no verbosity 3).
  _Migration:_ Add an arm for `VerbosityRefused` where the error is matched exhaustively.
- dependency `zaino-primitives` 0.5.0→0.6.0 crossed the requirement `^0.5.0`
### Internal
- The `OneShotGetChainTip` documentation names the reads it maps to.

## [0.4.0] - 2026-12-04
### Added
- `GetChainTipsError::Unsupported`: the validator does not answer `getchaintips`.
- `first_chain_tip` waits for a fresh validator's first block for five minutes at most and fails at once on a validator that cannot be reached or authenticated to. `SourceLifecycle::failure()` reports a source whose own background work has stopped.
- `OneShotGetStandardFee` and its resilient port `GetStandardFee`, mapping to `getstandardfee`; `GetStandardFeeError::Unsupported` for a validator without it.
- `OneShotGetNetworkInfo` and `OneShotPing` (with their resilient twins), implemented by the zcash-rpc adapter, the zebra composite and the mock.
### Changed
- `OneShotGetPreIndexCompactBlock::get_pre_index_compact_block(height)` becomes `OneShotGetCompactBlock::get_compact_block(height, pools)` and answers the complete `CompactBlock`: the block's compact data and its cumulative tree sizes, as one answer about one block, with the pool filter applied by the source. Its one consumer had to pair every answer with a verbose-block read for the tree sizes.
  _Migration:_ Call `get_compact_block(height, pools)` in place of `get_pre_index_compact_block(height)` plus `get_block_verbose(height, ..)`; pass `PoolFilter::all()` for an unfiltered block. An implementer builds the answer with `PreIndexCompactBlock::into_compact(chain_metadata, pools)`.
- `SendRawTransactionError` gains `RejectedByPolicy` (−26) and `AlreadyInChain` (−27) beside `Malformed` (−22) and `Rejected` (−25), with `legacy_code()` and `message()`; the zcash RPC adapter maps each code to its variant.
- `GetNetworkSolPs` takes a `SolutionRateWindow` (`Default`, `DifficultyAveraging`, `Blocks`) in place of `Option<u32>`: a non-positive `getnetworksolps` count is the difficulty averaging window, not the default (Q-34).
- `MAX_ADDRESS_QUERY_RESULTS` (100,000, zebrad 7's cap), and `TooManyResults { limit }` on `GetAddressTxidsError`, `GetAddressUtxosError` and `GetAddressDeltasError`; `GetStandardFeeError` gains `Unsupported`.
  _Migration:_ Exhaustive matches on these error enums must handle the new variants.
- `get_address_utxos` takes a `UtxoPage` (zebrad's `startHeight` and `maxEntries`); `UtxoPage::select` applies it the same way in every implementor.
- `FailureMode::InvalidSourceData`: the source's data decoded but broke its own contract (an in-process state answering off-shape). Non-retryable, like `Parse`, which it was reported as before.
- The `testing` feature and `mock::MockChain` are removed: `zaino-source-mock` is the one fake validator. This crate's tests run on a scripted test-only source: every generated resilient port is tested through `ValidatorClient`, and `PolledChainTip`'s tests, which a feature gate had kept from ever running, run deterministically on paused time.
- `get_transaction(txid, verbosity)` answers `TransactionAnswer` (`Raw` bytes or the validator's `Object`); `TransactionResponse` is removed.
- `OneShotGetBlockVerbose::get_block_verbose` and `OneShotGetBlockVerboseByHash::get_block_verbose_by_hash` take a `BlockVerbosity` and return the validator's whole `getblock` answer.
- `FailureMode::Busy`: the validator is up but would not take the request (HTTP 429 or 503), after the transport's own retries. `ValidatorClient` retries it. It no longer retries the error code `-1`, which is not a busy signal.
  _Migration:_ An exhaustive match on `FailureMode` handles `Busy`.
- dependency `zaino-primitives` 0.4.0→0.5.0 crossed the requirement `^0.4.0`
### Fixed
- `GetSubtreeRootsError::PoolUnavailable` documents what validators do: the node does not support the pool (zcashd: Ironwood). An inactive pool is answered empty, never refused.
### Internal
- Denies panicking code in production.
- Documentation and comments only: rustdoc builds without warnings.

## [0.3.0] - 2026-10-09
### Changed
- Rename the non-answer error `FetchError` to `NonDomainError`, and the `QueryError`/`SourceError` `Fetch` variant to `NonDomain` — it is the complement of a domain answer (unreachable, timed out, unauthorized, or an unusable/undecodable response), not specifically a transport.
  _Migration:_ Replace `zaino_source::FetchError` with `NonDomainError`, `FetchError::new`/`from_cause` with `NonDomainError::new`/`from_cause`, and `QueryError::Fetch`/`SourceError::Fetch` with the `NonDomain` variant.
- Add the `ValidatorSource` port contract: each adapter declares `type NonDomain: Error + Send + Sync + Into<NonDomainError>`, every `OneShot*` port gains it as a supertrait and returns `QueryError<E, Self::NonDomain>`, and `QueryError` gains a second type parameter `N` (defaulting to `NonDomainError`). The resilience wrapper erases `N` to the seam, so the consumer-facing `SourceError<E>` is unchanged.
  _Migration:_ External adapters implementing a `OneShot*` port must now `impl ValidatorSource` (set `type NonDomain = NonDomainError` if the adapter has no distinct non-domain type) and return `QueryError<E, Self::NonDomain>`.
- dependency `zaino-primitives` 0.3.0→0.4.0 crossed the requirement `^0.3.0`
### Fixed
- `NonDomainError` now preserves the concrete transport cause via `Error::source()` instead of flattening it into a message string, so an abort trail reaches the underlying error.

## [0.2.2] - 2026-09-26
### Added
- `OneShotGetCommitmentTreeRootsByHeight`, with its resilient twin `GetCommitmentTreeRootsByHeight`: tree roots at the best-chain block at a height, answering with the block's hash alongside the roots. The hash names which block answered, so a consumer pairing this query with a concurrent hash-addressed read can detect a reorg between the two.
### Changed
- dependency `zaino-primitives` 0.2.1→0.3.0 crossed the requirement `^0.2.1`
### Internal
- Tree sizes use the checked `TreeSize` type.
- Difficulty and ciphertexts use the checked `zaino-primitives` types.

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
- Two port layers. Each question is both a single-attempt `OneShot*` port
  (returning `QueryError`, implemented by adapters) and a canonical resilient
  port under the unqualified name (`GetBlock`, `GetChainTip`, … returning
  `SourceError`, bound by consumers). The resilient port is the default name
  because resilience is the default; reaching the single-attempt contract means
  naming the awkward `OneShot*`. The resilient ports are sealed, so only
  `ValidatorClient` implements them: a value satisfying a canonical port has
  provably been through the retry ladder.
- `#[resilient_port]` (in the new `zaino-source-macros` crate) — an attribute
  on a `OneShot*` trait that derives its resilient twin and the
  `ValidatorClient<V>` blanket impl, rewriting `QueryError<E>` ->
  `SourceError<E>`. The twin's signature is never restated and the
  retry/translation lives once in `ValidatorClient::with_retry`.
### Changed
- Every one-shot query port is renamed `GetX` -> `OneShotGetX`, freeing the
  canonical names for the resilient twins.
- `Resilient<V>` is renamed `ValidatorClient<V>`. It now implements the
  canonical resilient ports rather than carrying its own inherent methods, and
  forwards `SubscribeBlocks` / `SubscribeChainTip` unchanged.
  `SendRawTransaction` gets no resilient port — retrying a non-idempotent send
  risks a double-submit.
### Deprecated
### Removed
### Fixed

## [0.1.0] - 2026-08-14

### Added
- New crate. The driven ports for validator access: 36 single-method traits,
  one per question a consumer can ask about the chain, declared in
  `zaino-primitives` vocabulary with a per-question error type.
- `QueryError<E>` — separates `Domain(E)` (the validator answered, and this is
  the answer) from `Fetch(FetchError)` (the transport failed). The distinction
  is load-bearing: `Domain` is returned immediately, `Fetch` is retried.
- `FetchError` with a machine-readable `FailureMode`
  (`Connection | Timeout | HttpStatus(u16) | RpcError(i64) | Parse | Auth`),
  so retry policy is a function of the type and a zcashd legacy code can
  survive from the validator to the served response.
- `Resilient<V>` / `RetryPolicy` — retry with exponential backoff, replacing
  the hand-rolled consecutive-failure ladder in the ChainIndex sync loop.
  Deliberately does *not* implement the port traits: it has its own methods
  returning `SourceError`, so a consumer cannot be handed a bare adapter by
  mistake.
- `SourceLifecycle` (shutdown), `SubscribeChainTip` / `SubscribeBlocks`, and
  `PolledChainTip` (built and tested; not yet wired to a consumer).
- `mock::MockChain` behind the `testing` feature — an in-memory chain with
  failure injection, superseding `force_requests_against_source_to_fail`.
- Three mempool sourcing ports, for a consumer reconstructing a mempool rather
  than merely listing one:
  - `GetMempoolMetadata` (+ `MempoolTxMeta`) — `getrawmempool verbose`. Carries
    each transaction's *validator-reported* tip-at-entry height, a protocol
    field a consumer must not derive locally. Kept apart from `GetMempoolTxids`
    because it is a whole-mempool walk, so a consumer can poll the cheap listing
    and reach for this only on a diff.
  - `GetRawMempoolTransaction` — `getrawtransaction(txid, 0)`, with `NotFound`
    as a *domain* answer: a transaction leaving the mempool between listing and
    fetch is the normal race, not a failure.
  - `GetMempoolSourceTip` — the tip of the source that serves the mempool.
    Deliberately not `GetChainTip`, which implementations may route to whichever
    transport is fastest. A consumer tags its published set with this tip and
    later compares the tag against the chain; the comparison is only sound if
    the tag and the set came from one source.

### Changed
- Only `-1` (work queue full) and `-28` (in warmup) are retryable RPC codes.
  Every other code is the validator's considered reply, and asking again
  produces the same one.
- `GetSpentInfo` returns `Result<SpentInfo, _>` rather than
  `Result<Option<SpentInfo>, _>`, with domain rejections `NotSpent` (zcashd's
  `-5`) and `Unsupported` (`-32601`, which is what zebrad answers because it
  does not implement `getspentinfo`). The `Option` shape belonged to its
  neighbour `GetTxOut`, where an absent output is a successful query returning
  JSON `null`; `getspentinfo` has no null answer, so modelling absence as
  `None` forced every consumer to invent an error code on the way out.
- `GetMempoolTxidsError::Unavailable` and `GetMempoolMetadataError::Unavailable`
  now name one condition — *this validator does not expose a mempool* — and are
  actually produced, from `-32601` on `getrawmempool`. They were declared but
  unreachable, because both methods ran through a classifier that mapped every
  failure to `Fetch`. A consumer can now tell "stop asking, this node has no
  mempool" from "the request failed, try again", which is the distinction the
  variants existed to draw.

### Deprecated
### Removed
- `GetSpentInfoError::IndexUnavailable` — declared, documented, and never
  constructed anywhere. Replaced by `NotSpent` / `Unsupported`, which are
  produced.
- `GetMempoolSourceTipError` — the whole type. Its one variant (`NotReady`) was
  unproducible *by construction*, not by oversight: the port's single-source
  rule requires the tip to come from whichever transport serves the mempool,
  which is JSON-RPC, and that answer either carries a tip or fails at the
  transport level. `get_mempool_source_tip` is now typed
  `QueryError<Infallible>`, which says exactly that.

  Contrast `GetChainTipError::NotReady`, which stays: `GetChainTip` may be
  answered from the state database, and the ReadState adapter genuinely
  observes "no tip yet" as an answer. A domain variant one transport cannot see
  but another can is correct; one *no* transport can produce is not.

### Fixed
- `mock` is gated `#[cfg(any(test, feature = "testing"))]` rather than on the
  feature alone. Nothing in the workspace enables `testing`, so the module and
  its 13 tests were never compiled — a gap invisible to `cargo nextest`,
  because a module that is not compiled reports no failures. It was also hiding
  a compile error that only `--all-features` could reach.
