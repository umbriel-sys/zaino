//! Reading an address string from an untrusted source.

use zcash_address::{
    unified::{self, Encoding as _},
    ParseError, ToAddress as _, ZcashAddress,
};

/// The longest string read as anything but a Unified Address, in bytes.
///
/// A Sprout address, the longest of the others, has 95 characters. zebrad
/// uses the same bound.
pub const MAX_NON_UNIFIED_ADDRESS_LEN: usize = 128;

/// Parses an address string in time linear in its length.
///
/// [`ZcashAddress`]'s own parser tries Base58 on any string, which takes time
/// quadratic in its length. Here a string longer than
/// [`MAX_NON_UNIFIED_ADDRESS_LEN`] once trimmed is read as a Unified Address
/// or refused. Every other answer is that parser's.
pub fn parse_zcash_address(address: &str) -> Result<ZcashAddress, ParseError> {
    let address = address.trim();
    if address.len() <= MAX_NON_UNIFIED_ADDRESS_LEN {
        return address.parse();
    }
    match unified::Address::decode(address) {
        Ok((network, _revision, unified)) => Ok(ZcashAddress::from_unified(network, unified)),
        Err(unified::ParseError::NotUnified | unified::ParseError::UnknownPrefix(_)) => {
            Err(ParseError::NotZcash)
        }
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const P2PKH: &str = "t1fMAAnYrpwt1HQ8ZqxeFqVSSi6PQjwTLUm";
    const TEX: &str = "tex1s2rt77ggv6q989lr49rkgzmh5slsksa9khdgte";
    const SPROUT: &str = "zcWsmqT4X2V4jgxbgiCzyrAfRT1vi1F4sn7M5Pkh66izzw8Uk7LBGAH3DtcSMJeUb2pi3W4SQF8LMKkU2cUuVP68yAGcomL";
    const SAPLING: &str =
        "zs1z7rejlpsa98s2rrrfkwmaxu53e4ue0ulcrw0h4x5g8jl04tak0d3mm47vdtahatqrlkngh9slya";
    const UNIFIED: &str = "u1c4ndwzy9hx70zjdtq4qt4x3c7zm0fnh85g9thsc8sunjcpk905w898pdvw82gdpj2p0mggs9tm23u6mzwk3xn4q25fq4czglssz5l6rlj268wfamxn7z4pvmgxwfl55xf0ua2u03afw66579fplkh8mvx2tp6t8er3zvvvtvf8e43mjv7n32st3zpvamfpvmxdrnzesakax8jrq3l3e";

    fn padded(address: &str) -> String {
        let padding = " ".repeat(MAX_NON_UNIFIED_ADDRESS_LEN + 1);
        format!("{padding}{address}{padding}")
    }

    /// The bound changes no answer for an address of any kind, spaces around
    /// it included.
    #[test]
    fn every_kind_parses_as_the_library_parses_it() {
        assert!(SPROUT.len() <= MAX_NON_UNIFIED_ADDRESS_LEN);
        assert!(UNIFIED.len() > MAX_NON_UNIFIED_ADDRESS_LEN);
        for address in [P2PKH, TEX, SPROUT, SAPLING, UNIFIED] {
            let expected = address.parse::<ZcashAddress>().expect("a valid address");
            assert_eq!(parse_zcash_address(address), Ok(expected.clone()));
            assert_eq!(parse_zcash_address(&padded(address)), Ok(expected));
        }
        for malformed in ["", "not an address", &UNIFIED[..UNIFIED.len() - 1]] {
            assert_eq!(parse_zcash_address(malformed), malformed.parse());
        }
    }

    /// A long Base58 string is refused undecoded: decoding the longest here
    /// would take the best part of an hour.
    #[test]
    fn a_long_base58_string_is_refused_undecoded() {
        for len in [MAX_NON_UNIFIED_ADDRESS_LEN + 1, 1_000, 4 * 1024 * 1024] {
            let address = "9".repeat(len);
            assert_eq!(parse_zcash_address(&address), Err(ParseError::NotZcash));
            assert_eq!(
                parse_zcash_address(&padded(&address)),
                Err(ParseError::NotZcash)
            );
        }
    }
}
