//! The chain index's legacy type vocabulary, and its conversions to and from
//! the domain types ChainView and the mempool speak.
//!
//! The legacy shapes live in [`crate::legacy::chain`]; every conversion
//! between them and the domain is here.
//!
//! The wire conversions stay in [`super::wire_types`].

use std::collections::HashSet;

use zaino_chain::{ChainTxPosition, SpendStatus};
use zaino_primitives::types as domain;
use zaino_service::Placement;

use crate::error::ChainIndexError;

pub use crate::legacy::chain::{
    BestChainLocation, BlockHash, BlockIndex, ChainScope, Height, NonBestChainLocation, Outpoint,
    TransactionHash,
};

pub(crate) fn domain_outpoint(outpoint: &Outpoint) -> domain::Outpoint {
    domain::Outpoint {
        txid: domain::TransactionId::from(*outpoint.prev_txid()),
        index: outpoint.prev_index(),
    }
}

pub(crate) fn domain_hash(hash: BlockHash) -> domain::BlockHash {
    domain::BlockHash::from(hash.0)
}

pub(crate) fn local_hash(hash: domain::BlockHash) -> BlockHash {
    BlockHash(hash.into())
}

/// `None` beyond the protocol maximum, where no block can be.
pub(crate) fn domain_height(height: Height) -> Option<domain::Height> {
    domain::Height::try_from(height.0).ok()
}

pub(crate) fn local_height(height: domain::Height) -> Height {
    Height(u32::from(height))
}

pub(crate) fn domain_txid(txid: &TransactionHash) -> domain::TransactionId {
    domain::TransactionId::from(txid.0)
}

pub(crate) fn local_txid(txid: domain::TransactionId) -> TransactionHash {
    TransactionHash(txid.into())
}

pub(crate) fn domain_scope(scope: ChainScope) -> zaino_chain::ChainScope {
    match scope {
        ChainScope::Finalised => zaino_chain::ChainScope::Finalised,
        ChainScope::FullChain => zaino_chain::ChainScope::FullChain,
    }
}

pub(crate) fn block_index(block: domain::BlockRef) -> BlockIndex {
    BlockIndex {
        height: local_height(block.height),
        hash: local_hash(block.hash),
    }
}

/// The transaction that spent an outpoint, or `None` if none in scope did.
///
/// A spend whose spender is unknown is an error: `None` would claim the output
/// unspent.
pub(crate) fn spender(status: SpendStatus) -> Result<Option<TransactionHash>, ChainIndexError> {
    match status {
        SpendStatus::Unspent => Ok(None),
        SpendStatus::SpentBy { txid, .. } => Ok(Some(local_txid(txid))),
        other => Err(ChainIndexError::internal(format!(
            "outpoint is spent but its spender cannot be named: {other:?}"
        ))),
    }
}

/// Where a transaction is, in the legacy location shapes.
pub(crate) fn chain_locations(
    status: zaino_service::TransactionStatus,
) -> Result<(Option<BestChainLocation>, HashSet<NonBestChainLocation>), ChainIndexError> {
    let at = |position: ChainTxPosition| {
        (
            local_hash(position.block.hash),
            local_height(position.block.height),
        )
    };
    let best = match status.best {
        None => None,
        Some(Placement::Block(position)) => {
            let (hash, height) = at(position);
            Some(BestChainLocation::Block(hash, height))
        }
        Some(Placement::Mempool(Some(height))) => {
            Some(BestChainLocation::Mempool(local_height(height)))
        }
        Some(Placement::Mempool(None)) => {
            return Err(ChainIndexError::internal(
                "a coherent mempool placement without a height",
            ))
        }
    };
    let elsewhere = status
        .elsewhere
        .into_iter()
        .map(|placement| match placement {
            Placement::Block(position) => {
                let (hash, height) = at(position);
                NonBestChainLocation::Block(hash, height)
            }
            Placement::Mempool(height) => NonBestChainLocation::Mempool(height.map(local_height)),
        })
        .collect();
    Ok((best, elsewhere))
}

/// The consensus branch a transaction at `height` is validated under.
pub(crate) fn branch_id(
    network: &zebra_chain::parameters::Network,
    height: domain::Height,
) -> Option<u32> {
    zebra_chain::parameters::ConsensusBranchId::current(
        network,
        zebra_chain::block::Height(u32::from(height)),
    )
    .map(u32::from)
}

/// The addresses of an address-index request, checked as zebrad 7 checks them
/// whichever backend answers: at most 10,000, and no TEX or malformed address.
///
/// A rejection keeps zebrad's code and message (`-5` for an address, `-8` for
/// the count) and is served as an invalid argument. A PQ lookup string is
/// refused with `-5`: this interface serves legacy addresses only.
pub(crate) fn checked_addresses(
    request: &impl zebra_rpc::methods::ValidateAddresses,
    network: &zebra_chain::parameters::Network,
) -> Result<Vec<domain::CoinAddress>, ChainIndexError> {
    let refused = |code: i64, message: String| {
        ChainIndexError::invalid_request(crate::error::LegacyRpcError { code, message })
    };
    if let Some(lookup) = request
        .addresses()
        .iter()
        .find(|address| zebra_chain::transparent::pq_address::has_lookup_prefix(address))
    {
        return Err(refused(
            -5,
            format!("invalid address \"{lookup}\": PQ lookup strings are not served here"),
        ));
    }
    request
        .valid_addresses(network.kind())
        .map_err(|error| refused(i64::from(error.code()), error.message().to_string()))?
        .transparent
        .into_iter()
        .map(|address| {
            domain::TransparentAddress::try_new(address.to_string())
                .map(domain::CoinAddress::Legacy)
                .map_err(ChainIndexError::validator_rejected)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn domain_ref(height: u32, tag: u8) -> domain::BlockRef {
        domain::BlockRef {
            hash: domain::BlockHash::from([tag; 32]),
            height: domain::Height::try_from(height).expect("test height is in range"),
        }
    }

    #[test]
    fn identifiers_survive_the_round_trip() {
        let hash = BlockHash([7; 32]);
        assert_eq!(local_hash(domain_hash(hash)), hash);

        let txid = TransactionHash([9; 32]);
        assert_eq!(local_txid(domain_txid(&txid)), txid);

        let height = Height(1_234);
        assert_eq!(
            domain_height(height).map(local_height),
            Some(height),
            "a valid height survives"
        );
    }

    #[test]
    fn a_height_beyond_the_protocol_maximum_names_no_block() {
        assert_eq!(domain_height(Height(u32::MAX)), None);
    }

    /// The branch a transaction is validated under flips from NU6.3 to NU7 at
    /// exactly the public Testnet activation height (ZIP 259), which is what
    /// `getblockchaininfo.consensus` and `GetLightdInfo` report at the boundary.
    #[test]
    fn branch_id_flips_to_nu7_at_the_testnet_activation_height() {
        const NU6_3: u32 = 0x37a5_165b;
        const NU7: u32 = 0x7719_0ad9;
        let testnet = zebra_chain::parameters::Network::new_default_testnet();
        let at = |height: u32| {
            branch_id(
                &testnet,
                domain::Height::try_from(height).expect("test height is in range"),
            )
        };

        assert_eq!(at(4_465_025), Some(NU6_3));
        assert_eq!(at(4_465_026), Some(NU7));
        assert_eq!(at(4_465_027), Some(NU7));
    }

    #[test]
    fn a_block_ref_becomes_a_block_index() {
        let index = block_index(domain_ref(5, 3));
        assert_eq!(index.height, Height(5));
        assert_eq!(index.hash, BlockHash([3; 32]));
    }

    #[test]
    fn a_spend_with_no_nameable_spender_is_an_error_not_unspent() {
        assert_eq!(spender(SpendStatus::Unspent).expect("unspent"), None);
        assert_eq!(
            spender(SpendStatus::SpentBy {
                txid: domain::TransactionId::from([4; 32]),
                input_index: 0,
                list: domain::InputList::Legacy,
                height: domain::Height::GENESIS,
            })
            .expect("spent"),
            Some(TransactionHash([4; 32]))
        );
        assert!(spender(SpendStatus::SpentSpenderUnknown).is_err());
    }

    #[test]
    fn locations_keep_best_and_competing_placements_apart() {
        let status = zaino_service::TransactionStatus {
            best: Some(Placement::Block(ChainTxPosition {
                block: domain_ref(10, 1),
                tx_index: 0,
            })),
            elsewhere: vec![
                Placement::Block(ChainTxPosition {
                    block: domain_ref(10, 2),
                    tx_index: 1,
                }),
                Placement::Mempool(None),
            ],
        };

        let (best, others) = chain_locations(status).expect("convertible");
        assert_eq!(
            best,
            Some(BestChainLocation::Block(BlockHash([1; 32]), Height(10)))
        );
        assert_eq!(
            others,
            HashSet::from([
                NonBestChainLocation::Block(BlockHash([2; 32]), Height(10)),
                NonBestChainLocation::Mempool(None),
            ])
        );
    }

    #[test]
    fn a_coherent_mempool_placement_keeps_its_height() {
        let height = zaino_primitives::types::Height::try_from(11).expect("small");
        let status = zaino_service::TransactionStatus {
            best: Some(Placement::Mempool(Some(height))),
            elsewhere: Vec::new(),
        };
        let (best, _) = chain_locations(status).expect("convertible");
        assert_eq!(best, Some(BestChainLocation::Mempool(Height(11))));
        let heightless = zaino_service::TransactionStatus {
            best: Some(Placement::Mempool(None)),
            elsewhere: Vec::new(),
        };
        assert!(chain_locations(heightless).is_err());
    }

    /// The legacy code a rejection carries, as the JSON-RPC layer recovers it.
    fn legacy_code(error: &ChainIndexError) -> Option<i64> {
        std::iter::successors(Some(error as &(dyn std::error::Error + 'static)), |error| {
            error.source()
        })
        .find_map(|error| error.downcast_ref::<crate::error::LegacyRpcError>())
        .map(|rejection| rejection.code)
    }

    fn checked(addresses: Vec<String>) -> ChainIndexError {
        checked_addresses(
            &zebra_rpc::client::GetAddressBalanceRequest::new(addresses),
            &zebra_chain::parameters::Network::Mainnet,
        )
        .expect_err("the request must be refused")
    }

    /// A malformed address and a TEX address are both zebrad's `-5`, served as
    /// an invalid argument.
    #[test]
    fn malformed_and_tex_addresses_are_refused_with_minus_five() {
        for address in [
            "not an address",
            "textest1qyqszqgpqyqszqgpqyqszqgpqyqszqgpfcjgfy",
        ] {
            let error = checked(vec![address.to_string()]);
            assert_eq!(legacy_code(&error), Some(-5), "{address}");
            assert_eq!(
                error.kind(),
                crate::error::ChainIndexErrorKind::InvalidArgument
            );
        }
    }

    /// More than 10,000 addresses is zebrad's `-8`, before any is parsed.
    #[test]
    fn too_many_addresses_are_refused_with_minus_eight() {
        let error = checked(vec!["not an address".to_string(); 10_001]);
        assert_eq!(legacy_code(&error), Some(-8));
        assert!(error.to_string().contains("too many addresses"), "{error}");
        assert_eq!(
            error.kind(),
            crate::error::ChainIndexErrorKind::InvalidArgument
        );
    }
}
