//! The addresses of an address-index request, checked as zebrad v7 checks
//! them, for both transports.

use std::collections::HashSet;

use zaino_primitives::types::{
    parse_zcash_address, CoinAddress, PqLookupAddress, TransparentAddress, MAX_LOOKUP_LEN,
};
use zcash_address::{ConversionError, TryFromAddress};
use zcash_protocol::consensus::NetworkType;

/// zebrad's bound on the addresses of one request.
pub const MAX_REQUEST_ADDRESSES: usize = 10_000;

/// Why an address request is refused, worded as zebrad words it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AddressesError {
    /// More than [`MAX_REQUEST_ADDRESSES`] addresses (zebrad's −8).
    #[error("too many addresses: the limit is {MAX_REQUEST_ADDRESSES}")]
    TooMany,
    /// A TEX address, which no index entry can match (zebrad's −5).
    #[error(
        "TEX addresses are not supported by the address index, use the transparent P2PKH \
         address they were derived from"
    )]
    Tex,
    /// A malformed or non-transparent address (zebrad's −5).
    #[error("invalid address {address}: {reason}")]
    Invalid {
        /// The address as sent, cut after [`MAX_LOOKUP_LEN`] characters.
        address: String,
        /// Why it is refused.
        reason: String,
    },
}

/// A TEX address, and nothing else.
struct Tex;

impl TryFromAddress for Tex {
    type Error = core::convert::Infallible;

    fn try_from_tex(
        _network: NetworkType,
        _data: [u8; 20],
    ) -> Result<Self, ConversionError<Self::Error>> {
        Ok(Self)
    }
}

fn is_tex(address: &str) -> bool {
    parse_zcash_address(address).is_ok_and(|address| address.convert::<Tex>().is_ok())
}

/// `address` as a refusal quotes it. No address these methods take is longer
/// than the cut, and a gRPC refusal is a header.
fn quoted(address: &str) -> String {
    let mut characters = address.chars();
    let mut quoted: String = characters.by_ref().take(MAX_LOOKUP_LEN).collect();
    if characters.next().is_some() {
        quoted.push_str("...");
    }
    quoted
}

/// The addresses of a request: at most [`MAX_REQUEST_ADDRESSES`], each a
/// transparent P2PKH or P2SH address or a PQ lookup address, each once and
/// in the order sent.
pub fn checked_addresses(addresses: &[String]) -> Result<Vec<CoinAddress>, AddressesError> {
    if addresses.len() > MAX_REQUEST_ADDRESSES {
        return Err(AddressesError::TooMany);
    }
    let mut seen = HashSet::new();
    let mut checked = Vec::with_capacity(addresses.len());
    for address in addresses {
        let parsed = coin_address(address)?;
        if seen.insert(parsed.clone()) {
            checked.push(parsed);
        }
    }
    Ok(checked)
}

/// `address` as a legacy transparent address or a PQ lookup address
/// (ZIP 273) of whichever network its encoding names; the read refuses one
/// for another network than the chain's. A lookup address is kept under its
/// canonical spelling, so two spellings of one are one address.
fn coin_address(address: &str) -> Result<CoinAddress, AddressesError> {
    let invalid = |reason: String| AddressesError::Invalid {
        address: quoted(address),
        reason,
    };
    let legacy = match TransparentAddress::try_new(address) {
        Ok(legacy) => return Ok(CoinAddress::Legacy(legacy)),
        Err(error) => error,
    };
    if is_tex(address) {
        return Err(AddressesError::Tex);
    }
    match PqLookupAddress::parse_reported(address) {
        Ok(lookup) => Ok(CoinAddress::Pq(lookup)),
        // a unified `tu` string is refused for what makes it no lookup
        // address; anything else for what makes it no transparent address
        Err(error) if is_lookup_shaped(address) => Err(invalid(error.to_string())),
        Err(_) => Err(invalid(legacy.to_string())),
    }
}

/// Whether `address` carries a `tu` unified prefix, in either case.
fn is_lookup_shaped(address: &str) -> bool {
    let lower = address.to_ascii_lowercase();
    ["tu1", "tutest1", "turegtest1"]
        .iter()
        .any(|prefix| lower.starts_with(prefix))
}

#[cfg(test)]
mod tests {
    use super::*;

    const P2PKH: &str = "t1Hsc1LR8yKnbbe3twRp88p6vFfC5t7DLbs";
    const TEX: &str = "textest1qyqszqgpqyqszqgpqyqszqgpqyqszqgpfcjgfy";

    fn check(addresses: &[&str]) -> Result<Vec<CoinAddress>, AddressesError> {
        checked_addresses(
            &addresses
                .iter()
                .map(|a| (*a).to_owned())
                .collect::<Vec<_>>(),
        )
    }

    /// An address is kept once; TEX is refused in zebrad's words; anything
    /// else that is not transparent is named; the list is bounded.
    #[test]
    fn addresses_are_checked_as_zebrad_checks_them() {
        let address = CoinAddress::Legacy(TransparentAddress::try_new(P2PKH).expect("valid"));
        assert_eq!(check(&[P2PKH, P2PKH]), Ok(vec![address]));
        assert_eq!(check(&[TEX]), Err(AddressesError::Tex));
        assert_eq!(
            AddressesError::Tex.to_string(),
            "TEX addresses are not supported by the address index, use the transparent P2PKH \
             address they were derived from"
        );
        assert!(matches!(
            check(&["not an address"]),
            Err(AddressesError::Invalid { .. })
        ));
        assert_eq!(
            check(&vec!["x"; MAX_REQUEST_ADDRESSES + 1]),
            Err(AddressesError::TooMany)
        );
    }

    /// A refusal quotes an address of any length these methods take whole,
    /// and the start of a longer one.
    #[test]
    fn a_refusal_quotes_the_start_of_a_long_address() {
        for (sent, shown) in [
            ("9".repeat(MAX_LOOKUP_LEN), "9".repeat(MAX_LOOKUP_LEN)),
            (
                "é".repeat(4 * 1024 * 1024),
                format!("{}...", "é".repeat(MAX_LOOKUP_LEN)),
            ),
        ] {
            let Err(AddressesError::Invalid { address, .. }) = check(&[&sent]) else {
                panic!("refused as invalid");
            };
            assert_eq!(address, shown);
        }
    }
}
