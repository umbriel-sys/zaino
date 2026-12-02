//! Hold error types for the Indexer and related functionality.

use crate::serve::error::ServerError;

/// Zainod errors.
#[derive(Debug, thiserror::Error)]
pub enum IndexerError {
    /// Server based errors.
    #[error("Server error: {0}")]
    ServerError(#[from] ServerError),
    /// Configuration errors.
    #[error("Configuration error: {0}")]
    ConfigError(String),
    /// A key of the configuration before the service rewrite.
    #[error("Configuration error: `{key}` is no longer a key: use `{replacement}`")]
    OldConfigKey {
        /// The old key.
        key: &'static str,
        /// What replaced it.
        replacement: &'static str,
    },
    /// The validator's credentials or RPC client could not be set up.
    #[error("validator connection error: {0}")]
    ProbeError(#[from] zaino_rpc::ProbeError),
    /// The validator could not be connected to.
    #[error("validator connection error: {0}")]
    Validator(String),
    /// The validator's activation schedule is not the configured network's.
    #[error("{0}")]
    Network(#[from] zaino_source_zebra::AdoptError),
    /// The service did not start.
    #[error("service error: {0}")]
    Service(#[from] zaino_service::SpawnError),
    /// HTTP related errors due to invalid URI.
    #[error("HTTP error: Invalid URI {0}")]
    HttpError(#[from] http::Error),
    /// Returned from tokio joinhandles..
    #[error("Join handle error: Invalid URI {0}")]
    TokioJoinError(#[from] tokio::task::JoinError),
    /// Custom indexor errors.
    #[error("Misc indexer error: {0}")]
    MiscIndexerError(String),
    /// Admin endpoint and metrics recorder errors.
    #[cfg(feature = "health")]
    #[error("Metrics error: {0}")]
    MetricsError(String),
    /// Components failed because the validator stopped answering:
    /// restarting may clear it.
    #[error("Zaino lost its validator: {0}")]
    Restart(String),
    /// A component failed for a fault restarting cannot clear.
    #[error("Zaino failed: {0}")]
    Critical(String),
    /// Shutdown was requested (SIGTERM or ctrl-c) before Zaino served: the
    /// launch stopped, and a store already open was flushed.
    #[error("shutdown was requested before Zaino finished starting")]
    Interrupted,
    /// Zaino stopped, but its store did not flush.
    #[error("the store did not flush cleanly: {0}")]
    Flush(String),
}
