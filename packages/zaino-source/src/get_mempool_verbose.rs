//! Query: the validator's verbose mempool listing.

use std::future::Future;

use zaino_primitives::types::rpc::MempoolEntryVerbose;

use super::{QueryError, ValidatorSource};

/// Domain error for [`GetMempoolVerbose`].
#[derive(Debug, thiserror::Error, Clone, PartialEq, Eq)]
pub enum GetMempoolVerboseError {
    /// This validator does not expose a mempool: the condition
    /// [`GetMempoolTxidsError::Unavailable`](super::GetMempoolTxidsError::Unavailable)
    /// names.
    #[error("mempool unavailable")]
    Unavailable,
}

/// Every transaction in the validator's mempool, as its verbose listing
/// describes each.
///
/// Maps to `getrawmempool` with `verbose = true` over JSON-RPC: a
/// whole-mempool walk, like [`GetMempoolMetadata`](super::GetMempoolMetadata),
/// which reads two fields of the same answer for the mempool's own use. This
/// one is for serving the listing to a client.
#[zaino_source_macros::resilient_port]
pub trait OneShotGetMempoolVerbose: ValidatorSource + Send + Sync {
    /// Fetch the verbose listing.
    fn get_mempool_verbose(
        &self,
    ) -> impl Future<
        Output = Result<
            Vec<MempoolEntryVerbose>,
            QueryError<GetMempoolVerboseError, Self::NonDomain>,
        >,
    > + Send;
}
