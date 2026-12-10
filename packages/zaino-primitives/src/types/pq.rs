//! Post-quantum (PQ) transparent coins (ZIP 273, draft): the lock an output
//! carries, the key an index holds its coins under, and the lookup address a
//! client names that key by.
//!
//! Draft seams, each to revisit when ZIP 273 and its ZIP 316 typecode are
//! final: [`PQ_RECEIVER_TYPECODE`], [`PQ_RECEIVER_LEN`] and the lookup rule
//! of [`PqLookupAddress::parse`] (zcash/zips#1518 at `8d780770`;
//! lightwallet-protocol#39 at `a6adce61`).

use std::fmt;

use bech32::primitives::decode::CheckedHrpstring;
use bech32::{Bech32m, Fe32, Hrp};

use super::{Network, Script, TransparentAddress, TransparentAddressKey};

/// The ZIP 316 typecode of a PQ receiver (provisional).
pub const PQ_RECEIVER_TYPECODE: u64 = 0x04;
/// A PQ receiver's data: the scheme byte, then the 32-byte commitment.
pub const PQ_RECEIVER_LEN: usize = 33;
/// The longest lookup string decoded.
pub const MAX_LOOKUP_LEN: usize = 256;

/// ZIP 316's padding: the human-readable part, zero-filled to 16 bytes.
const HRP_PADDING_LEN: usize = 16;
/// Address Expiry metadata items, read and ignored.
const EXPIRY_HEIGHT_TYPECODE: u64 = 0xe0;
const EXPIRY_TIME_TYPECODE: u64 = 0xe1;

/// What a PQ output is locked to: no script, but a format, a signature scheme
/// within it, and a commitment to the script a spend reveals.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PqLock {
    /// The output format: how the output is read and spent.
    pub format: u8,
    /// The signature scheme within the format.
    pub scheme: u8,
    /// The commitment to the spending script.
    pub commitment: [u8; 32],
}

impl PqLock {
    /// The key an index holds this lock's coins under. Format 0 only: a
    /// decoder admits no other.
    pub fn key(&self) -> PqKey {
        PqKey {
            scheme: self.scheme,
            commitment: self.commitment,
        }
    }
}

/// What a transparent output is locked to: a script, or a PQ lock.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TransparentLock {
    /// A legacy output: its script.
    Script(Script),
    /// A PQ output.
    Pq(PqLock),
}

impl TransparentLock {
    /// The script of a legacy output; `None` for a PQ output, which has none.
    pub fn script(&self) -> Option<&Script> {
        match self {
            Self::Script(script) => Some(script),
            Self::Pq(_) => None,
        }
    }

    /// The lock of a PQ output.
    pub fn pq(&self) -> Option<&PqLock> {
        match self {
            Self::Script(_) => None,
            Self::Pq(lock) => Some(lock),
        }
    }
}

impl From<Script> for TransparentLock {
    fn from(script: Script) -> Self {
        Self::Script(script)
    }
}

/// How an index keys a format 0 PQ coin: its scheme and commitment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PqKey {
    /// The signature scheme.
    pub scheme: u8,
    /// The commitment.
    pub commitment: [u8; 32],
}

/// How an index keys a transparent coin of either kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CoinKey {
    /// A legacy coin: its address hash and script form.
    Legacy(TransparentAddressKey),
    /// A PQ coin.
    Pq(PqKey),
}

impl From<TransparentAddressKey> for CoinKey {
    fn from(key: TransparentAddressKey) -> Self {
        Self::Legacy(key)
    }
}

impl From<PqKey> for CoinKey {
    fn from(key: PqKey) -> Self {
        Self::Pq(key)
    }
}

/// Which of a transaction's two transparent input lists an input is in. Each
/// list is numbered from zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InputList {
    /// The legacy inputs (`vin`).
    Legacy,
    /// The PQ inputs (`pqvin`).
    Pq,
}

/// Why a string is not a PQ lookup address.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PqLookupError {
    /// Longer than [`MAX_LOOKUP_LEN`].
    #[error("longer than {MAX_LOOKUP_LEN} characters")]
    TooLong,
    /// Upper and lower case mixed.
    #[error("mixed case")]
    MixedCase,
    /// Not Bech32m.
    #[error("not Bech32m: {0}")]
    Encoding(String),
    /// A human-readable part other than this network's `tu` prefix.
    #[error("prefix `{found}` is not `{expected}`")]
    Prefix {
        /// The prefix read.
        found: String,
        /// The network's prefix.
        expected: &'static str,
    },
    /// Padding bits that are not zero, or more than four of them.
    #[error("non-zero or excess padding bits")]
    Padding,
    /// The payload is not a ZIP 316 item list.
    #[error("malformed unified address: {0}")]
    Malformed(&'static str),
    /// A unified address that does not name exactly one PQ receiver.
    #[error("not a PQ lookup address: {0}")]
    NotALookup(&'static str),
}

/// A PQ lookup address: a ZIP 316 Revision 2 `tu` unified address whose only
/// data item is one PQ receiver, naming the key coins are looked up by.
///
/// Holds the canonical string (lowercase, without metadata), whichever
/// spelling was parsed.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PqLookupAddress {
    canonical: String,
    key: PqKey,
}

impl PqLookupAddress {
    /// Parses `address` as a lookup address for `network`.
    ///
    /// The rule (zebra's and lightwalletd's drafts, and the shared vectors):
    /// at most [`MAX_LOOKUP_LEN`] characters, untrimmed; one case throughout;
    /// Bech32m under exactly the network's `tu` prefix; at most four padding
    /// bits, all zero; items in ascending typecode order; exactly one data
    /// item, typecode [`PQ_RECEIVER_TYPECODE`] of [`PQ_RECEIVER_LEN`] bytes;
    /// Address Expiry items ignored, any other MUST-understand item refused,
    /// SHOULD-understand ones ignored. Any scheme byte is accepted.
    pub fn parse(address: &str, network: Network) -> Result<Self, PqLookupError> {
        if address.len() > MAX_LOOKUP_LEN {
            return Err(PqLookupError::TooLong);
        }
        let lower = address.chars().any(|c| c.is_ascii_lowercase());
        let upper = address.chars().any(|c| c.is_ascii_uppercase());
        if lower && upper {
            return Err(PqLookupError::MixedCase);
        }
        let address = address.to_ascii_lowercase();
        let checked = CheckedHrpstring::new::<Bech32m>(&address)
            .map_err(|error| PqLookupError::Encoding(error.to_string()))?;
        let expected = lookup_prefix(network);
        if checked.hrp().as_str() != expected {
            return Err(PqLookupError::Prefix {
                found: checked.hrp().as_str().to_owned(),
                expected,
            });
        }
        check_padding(&checked)?;
        let jumbled: Vec<u8> = checked.byte_iter().collect();
        let raw = f4jumble::f4jumble_inv(&jumbled)
            .map_err(|_| PqLookupError::Malformed("payload length"))?;
        let items_len = raw
            .len()
            .checked_sub(HRP_PADDING_LEN)
            .ok_or(PqLookupError::Malformed("no padding"))?;
        let (items, padding) = raw.split_at(items_len);
        if padding != hrp_padding(expected) {
            return Err(PqLookupError::Malformed("padding is not the prefix"));
        }
        let key = single_pq_receiver(items)?;
        Self::from_key(key, network)
    }

    /// Parses a lookup address a validator reported, on whichever network
    /// its prefix names: a reply is the validator's own chain's.
    pub fn parse_reported(address: &str) -> Result<Self, PqLookupError> {
        let on = |network| Self::parse(address, network);
        on(Network::Mainnet)
            .or_else(|_| on(Network::PubTestnet))
            .or_else(|_| on(Network::Regtest))
    }

    /// The lock of the coins it names: the receiver typecode fixes format 0.
    pub fn lock(&self) -> PqLock {
        PqLock {
            format: 0,
            scheme: self.key.scheme,
            commitment: self.key.commitment,
        }
    }

    /// The canonical lookup address of `key` on `network`. The encoding
    /// cannot fail for a 33-byte receiver under a network's prefix; the
    /// error is the encoders', carried rather than asserted away.
    pub fn from_key(key: PqKey, network: Network) -> Result<Self, PqLookupError> {
        Ok(Self {
            canonical: encode(key, lookup_prefix(network))?,
            key,
        })
    }

    /// The key it names.
    pub fn key(&self) -> PqKey {
        self.key
    }

    /// Whether it is `network`'s address: its prefix is that network's.
    pub fn is_for(&self, network: Network) -> bool {
        Self::from_key(self.key, network).is_ok_and(|own| own.canonical == self.canonical)
    }

    /// The canonical string.
    pub fn as_str(&self) -> &str {
        &self.canonical
    }
}

impl fmt::Display for PqLookupAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.canonical)
    }
}

/// The address of a transparent coin of either kind, as a request names it
/// and a reply reports it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum CoinAddress {
    /// A legacy P2PKH or P2SH address.
    Legacy(TransparentAddress),
    /// A PQ lookup address.
    Pq(PqLookupAddress),
}

impl CoinAddress {
    /// Whether a node on `network` can hold coins under it.
    pub fn is_for(&self, network: Network) -> bool {
        match self {
            Self::Legacy(address) => address.is_for(network),
            Self::Pq(address) => address.is_for(network),
        }
    }

    /// The key an index holds its coins under.
    pub fn key(&self) -> CoinKey {
        match self {
            Self::Legacy(address) => CoinKey::Legacy(address.key()),
            Self::Pq(address) => CoinKey::Pq(address.key()),
        }
    }

    /// The address string: canonical for a lookup address.
    pub fn as_str(&self) -> &str {
        match self {
            Self::Legacy(address) => address.as_str(),
            Self::Pq(address) => address.as_str(),
        }
    }

    /// The legacy address; `None` for a lookup address.
    pub fn legacy(&self) -> Option<&TransparentAddress> {
        match self {
            Self::Legacy(address) => Some(address),
            Self::Pq(_) => None,
        }
    }
}

impl From<TransparentAddress> for CoinAddress {
    fn from(address: TransparentAddress) -> Self {
        Self::Legacy(address)
    }
}

impl From<PqLookupAddress> for CoinAddress {
    fn from(address: PqLookupAddress) -> Self {
        Self::Pq(address)
    }
}

impl From<CoinAddress> for String {
    fn from(address: CoinAddress) -> Self {
        match address {
            CoinAddress::Legacy(address) => String::from(address),
            CoinAddress::Pq(address) => address.canonical,
        }
    }
}

/// The Revision 2 transparent-including prefix of `network`. Testnet and
/// Regtest differ, unlike legacy transparent addresses.
fn lookup_prefix(network: Network) -> &'static str {
    match network {
        Network::Mainnet => "tu",
        Network::PubTestnet | Network::ConfiguredTestnet => "tutest",
        Network::Regtest => "turegtest",
    }
}

fn hrp_padding(prefix: &str) -> [u8; HRP_PADDING_LEN] {
    let mut padding = [0u8; HRP_PADDING_LEN];
    for (slot, byte) in padding.iter_mut().zip(prefix.bytes()) {
        *slot = byte;
    }
    padding
}

/// BIP 173: the bits left over after the last whole byte are at most four,
/// and zero.
fn check_padding(checked: &CheckedHrpstring<'_>) -> Result<(), PqLookupError> {
    let words: Vec<Fe32> = checked.fe32_iter::<std::vec::IntoIter<u8>>().collect();
    let extra = words.len().saturating_mul(5) % 8;
    if extra > 4 {
        return Err(PqLookupError::Padding);
    }
    let mask = (1u8 << extra).saturating_sub(1);
    match words.last() {
        Some(last) if last.to_u8() & mask != 0 => Err(PqLookupError::Padding),
        _ => Ok(()),
    }
}

/// A canonical CompactSize at the front of `bytes`, and the rest.
fn compact_size(bytes: &[u8]) -> Option<(u64, &[u8])> {
    let (&first, rest) = bytes.split_first()?;
    match first {
        0..=0xfc => Some((u64::from(first), rest)),
        0xfd => {
            let (value, rest) = rest.split_first_chunk::<2>()?;
            let value = u16::from_le_bytes(*value);
            (value >= 0xfd).then_some((u64::from(value), rest))
        }
        0xfe => {
            let (value, rest) = rest.split_first_chunk::<4>()?;
            let value = u32::from_le_bytes(*value);
            (value > 0xffff).then_some((u64::from(value), rest))
        }
        0xff => None,
    }
}

/// The one PQ receiver of a ZIP 316 item list, per the lookup rule.
fn single_pq_receiver(mut items: &[u8]) -> Result<PqKey, PqLookupError> {
    let mut key = None;
    let mut previous = None;
    while !items.is_empty() {
        let (typecode, rest) =
            compact_size(items).ok_or(PqLookupError::Malformed("item typecode"))?;
        let (len, rest) = compact_size(rest).ok_or(PqLookupError::Malformed("item length"))?;
        let len = usize::try_from(len).map_err(|_| PqLookupError::Malformed("item length"))?;
        let (data, rest) = rest
            .split_at_checked(len)
            .ok_or(PqLookupError::Malformed("item truncated"))?;
        items = rest;
        if previous.is_some_and(|previous| typecode <= previous) {
            return Err(PqLookupError::Malformed("items out of order"));
        }
        previous = Some(typecode);
        match typecode {
            PQ_RECEIVER_TYPECODE => {
                let (&scheme, commitment) = data
                    .split_first()
                    .filter(|_| data.len() == PQ_RECEIVER_LEN)
                    .ok_or(PqLookupError::NotALookup("PQ receiver is not 33 bytes"))?;
                let commitment = <[u8; 32]>::try_from(commitment)
                    .map_err(|_| PqLookupError::NotALookup("PQ receiver is not 33 bytes"))?;
                key = Some(PqKey { scheme, commitment });
            }
            EXPIRY_HEIGHT_TYPECODE if data.len() == 4 => {}
            EXPIRY_TIME_TYPECODE if data.len() == 8 => {}
            EXPIRY_HEIGHT_TYPECODE | EXPIRY_TIME_TYPECODE => {
                return Err(PqLookupError::Malformed("address expiry length"))
            }
            // unknown MUST-understand metadata
            0xe2..=0xfc => return Err(PqLookupError::Malformed("unknown MUST-understand item")),
            // unknown SHOULD-understand metadata
            0xc0..=0xdf => {}
            _ => return Err(PqLookupError::NotALookup("another receiver")),
        }
    }
    key.ok_or(PqLookupError::NotALookup("no PQ receiver"))
}

/// Bech32m of F4Jumble(`04 21 scheme commitment` ‖ padded prefix).
fn encode(key: PqKey, prefix: &'static str) -> Result<String, PqLookupError> {
    let mut raw = vec![0x04, 0x21, key.scheme];
    raw.extend(key.commitment);
    raw.extend(hrp_padding(prefix));
    let jumbled =
        f4jumble::f4jumble(&raw).map_err(|_| PqLookupError::Malformed("payload length"))?;
    let hrp = Hrp::parse(prefix).map_err(|error| PqLookupError::Encoding(error.to_string()))?;
    bech32::encode::<Bech32m>(hrp, &jumbled)
        .map_err(|error| PqLookupError::Encoding(error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shared lookup-string vectors, as zebra's draft carries them
    /// (ZcashFoundation/zebra `pq-transparent-upstream` at `bf9a6a3`,
    /// `zebra-chain/src/transparent/pq_address/pq_ua_lookup_vectors.json`):
    /// written by an encoder independent of every parser.
    const VECTORS: &str = include_str!("test_vectors/pq_ua_lookup_vectors.json");

    fn network(name: &str) -> Network {
        match name {
            "main" => Network::Mainnet,
            "test" => Network::PubTestnet,
            "regtest" => Network::Regtest,
            other => panic!("unknown vector network {other}"),
        }
    }

    /// Every vector: an eligible string parses to its scheme and commitment
    /// and re-encodes to its canonical form; every other string is refused.
    #[test]
    fn the_shared_vectors_hold() {
        let vectors: serde_json::Value = serde_json::from_str(VECTORS).expect("valid JSON");
        let cases = vectors["cases"].as_array().expect("cases");
        assert_eq!(cases.len(), 74);
        for case in cases {
            let name = case["name"].as_str().expect("name");
            let network = network(case["network"].as_str().expect("network"));
            let parsed =
                PqLookupAddress::parse(case["address"].as_str().expect("address"), network);
            match case["lookup_eligible"].as_bool().expect("eligibility") {
                true => {
                    let parsed = parsed.unwrap_or_else(|error| panic!("{name}: {error}"));
                    assert_eq!(
                        u64::from(parsed.key().scheme),
                        case["scheme"].as_u64().expect("scheme"),
                        "{name}"
                    );
                    assert_eq!(
                        hex(&parsed.key().commitment),
                        case["commitment_hex"].as_str().expect("commitment"),
                        "{name}"
                    );
                    assert_eq!(
                        parsed.as_str(),
                        case["canonical"].as_str().expect("canonical"),
                        "{name}"
                    );
                }
                false => assert!(parsed.is_err(), "{name} must be refused"),
            }
        }
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    /// A configured testnet uses the Testnet prefix; each network refuses
    /// another's string.
    #[test]
    fn the_prefix_is_the_networks() {
        let key = PqKey {
            scheme: 1,
            commitment: [7; 32],
        };
        let of = |network| PqLookupAddress::from_key(key, network).expect("encodes");
        let test = of(Network::PubTestnet);
        assert!(test.as_str().starts_with("tutest1"));
        assert_eq!(of(Network::ConfiguredTestnet), test);
        assert_eq!(
            PqLookupAddress::parse(test.as_str(), Network::ConfiguredTestnet),
            Ok(test.clone())
        );
        assert!(of(Network::Mainnet).as_str().starts_with("tu1"));
        assert!(of(Network::Regtest).as_str().starts_with("turegtest1"));
        for other in [Network::Mainnet, Network::Regtest] {
            assert!(matches!(
                PqLookupAddress::parse(test.as_str(), other),
                Err(PqLookupError::Prefix { .. })
            ));
        }
    }

    /// A reported address parses on the network its prefix names, and names
    /// a format-0 lock on its key.
    #[test]
    fn a_reported_address_parses_on_its_own_network() {
        let key = PqKey {
            scheme: 1,
            commitment: [5; 32],
        };
        for network in [Network::Mainnet, Network::PubTestnet, Network::Regtest] {
            let address = PqLookupAddress::from_key(key, network).expect("encodes");
            assert_eq!(
                PqLookupAddress::parse_reported(address.as_str()),
                Ok(address.clone())
            );
            assert_eq!(
                address.lock(),
                PqLock {
                    format: 0,
                    scheme: 1,
                    commitment: [5; 32],
                }
            );
        }
        assert!(PqLookupAddress::parse_reported("t1notalookupaddress").is_err());
    }

    /// An all-uppercase string names the same key and is reported lowercase;
    /// an over-long one is refused before decoding.
    #[test]
    fn spellings_have_one_canonical_form() {
        let key = PqKey {
            scheme: 1,
            commitment: [9; 32],
        };
        let canonical = PqLookupAddress::from_key(key, Network::Mainnet).expect("encodes");
        let upper = canonical.as_str().to_ascii_uppercase();
        assert_eq!(
            PqLookupAddress::parse(&upper, Network::Mainnet),
            Ok(canonical)
        );
        assert_eq!(
            PqLookupAddress::parse(&"t".repeat(MAX_LOOKUP_LEN + 1), Network::Mainnet),
            Err(PqLookupError::TooLong)
        );
    }
}
