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

## [0.5.1] - 2026-12-16
### Changed
- dependency `zaino-source` 0.4.0→0.5.0 crossed the requirement `^0.4.0`
### Fixed
- A `null` result is an answer, returned as `Value::Null`. It was refused as `NullResult`, so `ping` and `gettxout` for an output that is not unspent failed with −32603 against every validator. `NullResult` is now a response with neither a `result` nor an `error` member.

## [0.5.0] - 2026-12-04
### Added
- Home of the network utilities every endpoint needs: `net` (address resolution: `resolve_socket_addr`, `try_resolve_address`, `AddressResolution`) and `ensure_default_crypto_provider` (the process-level rustls provider), both moved from `zaino-common`. No longer depends on `zaino-common`.
### Changed
- `auth_from_parts` sends no credentials when none are configured and refuses a user without a password or the reverse (`ProbeError::IncompleteCredentials`); the `"xxxxxx"` stand-in pair is gone.
- `RpcClient` keeps at most `RpcClientConfig::max_in_flight` requests in flight (new field, default `DEFAULT_MAX_IN_FLIGHT` = 64); the rest wait their turn for no longer than the request timeout, then fail with the new `RpcError::Saturated`. zebrad and zakura serve 100 requests at once and answer the rest HTTP 429, which failed the read. A busy validator (HTTP 429 or 503) is asked again up to `max_retries` times, then the call fails with the new `RpcError::Busy`. `RpcError::WorkQueueExhausted`, which was never returned, is removed. The errors metric has `busy` and `saturated` outcomes.
  _Migration:_ A `RpcClientConfig` literal names `max_in_flight` or ends with `..RpcClientConfig::default()`. An exhaustive match on `RpcError` handles `Busy` and `Saturated` and drops `WorkQueueExhausted`.
- dependency `zaino-source` 0.3.0→0.4.0 crossed the requirement `^0.3.0`
### Fixed
- An error code `-1` is no longer retried as "work queue full". zebrad and zakura answer `-1` for any failed request, invalid parameters among them, so each one cost five retries and 2.5 seconds before the same error came back. No error object is asked again.
- An error object is read whatever HTTP status carried it (zebrad and zakura answer a request they cannot read with a 400 or 413 and the error in the body); it was reduced to `http status 400`. A 401 or 403 stays an auth failure.
- A connection error no longer carries the validator's URL. Its text reaches Zaino's own clients.
### Internal
- Denies panicking code in production: address validation splits strings instead of indexing them, and counters saturate.
- Documentation and comments only.

## [0.4.0] - 2026-10-09
### Changed
- `From<RpcError>` now converts into `zaino_source::NonDomainError` (renamed from `FetchError`); a coded JSON-RPC refusal carries the server's message directly rather than a `to_string()` of the whole error.
- dependency `zaino-source` 0.2.2→0.3.0 crossed the requirement `^0.2.2`

## [0.3.0] - 2026-09-26
### Changed
- `RpcClient::call` / `call_with_timeout` take `method: &'static str` (bounds metric-label cardinality). Outbound metrics are now `zaino.rpc.outbound.duration_seconds{method}` and `zaino.rpc.outbound.errors_total{method,outcome}` (`transport_error`, `rpc_error`, `retried`).
  _Migration:_ Pass method names as string literals. Removed metrics: `zaino.rpc.outbound.requests_total`, `request_duration_seconds`, `retries_total`. Feature `prometheus` removed.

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
- Republished against `zaino-source` 0.2.0. The `RpcError` ->
  `zaino_source::FetchError` conversion is unchanged; the retrying consumer it
  serves is now named `ValidatorClient` (formerly `Resilient`).
### Deprecated
### Removed
### Fixed

## [0.1.0] - 2026-08-14

### Added
- New crate. The JSON-RPC transport, replacing `zaino-fetch`'s
  `JsonRpSeeConnector`: HTTP, the request/response envelope, authentication,
  and retry-on-`-1`.
- `RpcClient` / `RpcClientConfig`. `call()` returns a raw `serde_json::Value` —
  response parsing is the adapter's job, which is what lets one client serve
  both the production adapter and the live tests' independent oracle.
- `RpcError`, convertible into `zaino_source::FetchError` so the source layer's
  `FailureMode` classification works end to end.
- `probe_node` / `auth_from_parts` — startup validator handshake, 6 attempts
  3 seconds apart.
- `metric_names` — the outbound RPC metric names, moved from `zainod` because
  this crate is what emits them. Registration and descriptions stay with the
  daemon.
- `MAX_RESPONSE_BYTES` (32 MiB) and a chunk-wise capped body reader. Responses
  are deserialized into memory, so an uncapped read let a compromised,
  misconfigured, or impersonated validator exhaust the process's memory with a
  single reply. Bodies are now abandoned part-way rather than buffered, and the
  new `RpcError::ResponseBodyTooLarge` classifies as `FailureMode::Parse` so
  `Resilient` does not re-issue the request and buffer the same body again.
- `RpcClient::call_with_timeout` and `HEAVY_METHOD_TIMEOUT` (120s), for the few
  methods that are inherently heavy on the validator (`getrawmempool verbose`
  walks the whole mempool). The client-wide timeout (30s) stays tight for the
  small, fast RPCs that dominate traffic. The constant must exceed that default
  or the override is inert; a unit test pins the relationship.

### Changed
### Deprecated
### Removed
### Fixed
- `probe_node` returns an error instead of calling `std::process::exit(1)`, as
  its predecessor in `zaino-fetch` did. Exiting the process from a library made
  the startup path untestable and gave an embedding process no say in its own
  shutdown.
