//! Response parsing: JSON-RPC `serde_json::Value` → zaino-primitives types.
//!
//! Each function corresponds to one RPC method's response format as
//! returned by Zebra.
//!
//! # When to be lenient
//!
//! This backend must work against any validator serving the Zcash JSON-RPC
//! interface, so it cannot fail merely because a response is unfamiliar. But
//! leniency is not uniform, and the rule is what a wrong value would *do*:
//!
//! - **Lenient where the value is informational.** An unrecognised
//!   `getchaintips` status becomes [`ChainTipStatus::Unknown`]. The tip still
//!   exists and the caller still learns of it; discarding the whole listing
//!   over one unfamiliar label would lose far more than it protects.
//! - **Strict where Zaino acts on the value.** An unrecognised network upgrade
//!   status fails the parse outright, because Zaino adopts the upgrade schedule
//!   from `getblockchaininfo` as its activation heights. Skipping an entry we
//!   did not understand would leave Zaino running consensus rules its validator
//!   is not, and a silently short schedule is far worse than a loud failure.
//!
//! The same rule governs absence. A missing optional field is `None`, but a
//! field that is present and malformed is an error: "the pool is not active"
//! and "the response is garbled" are different facts, and conflating them makes
//! a broken validator look like a pre-activation block.

use incrementalmerkletree::frontier::CommitmentTree;
use zaino_primitives::types::{
    rpc::{
        BlockDelta, BlockDeltas, BlockHeaderVerbose, BlockSubsidy, ChainTip, ChainTipStatus,
        FundingStream, InputDelta, LocalAddress, LockboxStream, MempoolEntryVerbose, MiningInfo,
        NetworkEntry, NetworkInfo, NodeInfo, OutputDelta, PeerInfo, PqInputDelta, PqOutputDelta,
        SpentInfo, StandardFee, TxOut,
    },
    AbsoluteChainWork, AddressBalance, AddressDelta, BlockCommitments, BlockConfirmations,
    BlockHash, BlockchainInfo, CoinAddress, CompactDifficulty, ConsensusBranchId,
    ConsensusBranchIds, Height, InputList, MerkleRoot, Network, NetworkUpgradeInfo,
    NetworkUpgradeStatus, PqLookupAddress, Script, ShieldedPoolFreeze, SignedZatoshis, SubtreeRoot,
    TransactionId, TransparentAddress, TransparentAddressError, TransparentLock, TreeRoot,
    TreeRootInfo, TreeRoots, TreeSize, TreeSizeOutOfRange, Treestate, TxConfirmations, Utxo,
    ValuePoolBalance, Zatoshis, ZatoshisFlowSum,
};
use zaino_source::MempoolTxMeta;

mod getblock;

pub(crate) use getblock::parse_script_pub_key;
pub(crate) use getblock::{parse_block_verbose, parse_transaction_verbose};

// ---------------------------------------------------------------------------
// Scalar helpers
// ---------------------------------------------------------------------------

/// Read a required field, failing with the field's name rather than the whole
/// object — an error naming `"confirmations"` is actionable where one quoting
/// 64 characters of JSON is not.
pub(crate) fn field<'a>(
    value: &'a serde_json::Value,
    name: &'static str,
) -> Result<&'a serde_json::Value, ParseError> {
    value.get(name).ok_or(ParseError::MissingField(name))
}

/// Read an optional field, treating JSON `null` as absent.
///
/// Validators express "not applicable" both by omitting a key and by sending
/// it as `null`; a consumer cannot act on the difference, so both become `None`.
pub(crate) fn opt_field<'a>(
    value: &'a serde_json::Value,
    name: &'static str,
) -> Option<&'a serde_json::Value> {
    value.get(name).filter(|v| !v.is_null())
}

pub(crate) fn as_str(value: &serde_json::Value) -> Result<&str, ParseError> {
    value
        .as_str()
        .ok_or_else(|| ParseError::unexpected("string", value))
}

pub(crate) fn as_u64(value: &serde_json::Value) -> Result<u64, ParseError> {
    value
        .as_u64()
        .ok_or_else(|| ParseError::unexpected("u64", value))
}

pub(crate) fn as_u32(value: &serde_json::Value) -> Result<u32, ParseError> {
    let n = as_u64(value)?;
    u32::try_from(n).map_err(|_| ParseError::Overflow(n))
}

pub(crate) fn as_i64(value: &serde_json::Value) -> Result<i64, ParseError> {
    value
        .as_i64()
        .ok_or_else(|| ParseError::unexpected("i64", value))
}

pub(crate) fn as_f64(value: &serde_json::Value) -> Result<f64, ParseError> {
    value
        .as_f64()
        .ok_or_else(|| ParseError::unexpected("f64", value))
}

pub(crate) fn as_bool(value: &serde_json::Value) -> Result<bool, ParseError> {
    value
        .as_bool()
        .ok_or_else(|| ParseError::unexpected("bool", value))
}

pub(crate) fn as_height(value: &serde_json::Value) -> Result<Height, ParseError> {
    let h = as_u32(value)?;
    Height::try_from(h).map_err(|e| ParseError::Height(e.to_string()))
}

/// Parse a `confirmations` field reported for a block.
///
/// The primitives door is the validation: an integer that encodes no block
/// state — `0` (the mempool state, which a block does not have), anything
/// below `-1`, a count past `u32` — fails the parse rather than flowing
/// through as a number downstream code would misread.
fn as_block_confirmations(value: &serde_json::Value) -> Result<BlockConfirmations, ParseError> {
    BlockConfirmations::try_from_rpc_i64(as_i64(value)?).map_err(ParseError::Confirmations)
}

/// Parse a `confirmations` field reported for a transaction or its outputs,
/// where `0` is the mempool. Same discipline as [`as_block_confirmations`].
fn as_tx_confirmations(value: &serde_json::Value) -> Result<TxConfirmations, ParseError> {
    TxConfirmations::try_from_rpc_i64(as_i64(value)?).map_err(ParseError::Confirmations)
}

// ---------------------------------------------------------------------------
// 32-byte values
//
// This interface writes some 32-byte values byte-reversed and others in their
// natural order, and both are 64 hex characters, so nothing but knowing the
// field distinguishes them. Choosing wrongly does not fail — it yields a
// silently mirrored value.
//
// So no parser below decodes raw bytes and picks an order. Each *domain type*
// gets one constructor here with its order baked in, and call sites name the
// type they want. `reversed` and `natural` are private to this section and are
// never called from a response parser.
//
// Verified against zebrad's `get_block_header` (`zebra-rpc` `methods.rs`):
// hashes, the merkle root, the nonce and `finalsaplingroot` are written
// reversed; `blockcommitments` is the header's bytes before Sapling and
// reversed from it. Domain values are the header's own bytes.
// ---------------------------------------------------------------------------

/// Decode a 32-byte value written byte-reversed (RPC display order).
fn reversed(value: &serde_json::Value) -> Result<[u8; 32], ParseError> {
    let bytes = hex::decode(as_str(value)?).map_err(|e| ParseError::Hex(e.to_string()))?;
    let mut le: [u8; 32] = bytes
        .try_into()
        .map_err(|b: Vec<u8>| ParseError::WrongLength {
            expected: 32,
            got: b.len(),
        })?;
    le.reverse();
    Ok(le)
}

/// A transaction id. Reversed on the wire.
pub(crate) fn as_txid(value: &serde_json::Value) -> Result<TransactionId, ParseError> {
    reversed(value).map(TransactionId::from)
}

/// A transaction merkle root. Reversed on the wire, like a hash.
fn as_merkle_root(value: &serde_json::Value) -> Result<MerkleRoot, ParseError> {
    reversed(value).map(MerkleRoot::from)
}

/// `finalsaplingroot`: reversed on the wire; all zeros below Sapling
/// activation, where there is no root.
fn as_final_sapling_root(value: &serde_json::Value) -> Result<Option<TreeRoot>, ParseError> {
    let bytes = reversed(value)?;
    Ok((bytes != [0; 32]).then(|| TreeRoot::new(bytes)))
}

/// A header or block reply's `(blockcommitments, finalsaplingroot)`. The
/// commitments are the header's bytes before Sapling and reversed from it.
fn header_commitments(
    value: &serde_json::Value,
) -> Result<(Option<BlockCommitments>, Option<TreeRoot>), ParseError> {
    let root = opt_field(value, "finalsaplingroot")
        .map(as_final_sapling_root)
        .transpose()?
        .flatten();
    let commitments = opt_field(value, "blockcommitments")
        .map(|bytes| match root {
            Some(_) => reversed(bytes),
            None => natural(bytes),
        })
        .transpose()?
        .map(BlockCommitments::from);
    Ok((commitments, root))
}

/// A commitment tree root. Natural order.
fn as_tree_root(value: &serde_json::Value) -> Result<TreeRoot, ParseError> {
    natural(value).map(TreeRoot::new)
}

/// An Equihash nonce. Reversed on the wire.
fn as_nonce(value: &serde_json::Value) -> Result<[u8; 32], ParseError> {
    reversed(value)
}

/// `chainwork`: big-endian hex of up to 32 bytes (zcashd). Absent, or
/// zebrad's `0`, is none.
fn opt_chainwork(value: &serde_json::Value) -> Result<Option<AbsoluteChainWork>, ParseError> {
    let Some(work) = opt_field(value, "chainwork") else {
        return Ok(None);
    };
    let mut bytes = [0u8; 32];
    match work {
        serde_json::Value::Number(_) => {
            let low = as_u64(work)?.to_be_bytes();
            for (slot, byte) in bytes.iter_mut().rev().zip(low.iter().rev()) {
                *slot = *byte;
            }
        }
        _ => {
            let decoded = hex::decode(as_str(work)?).map_err(|e| ParseError::Hex(e.to_string()))?;
            if decoded.len() > bytes.len() {
                return Err(ParseError::WrongLength {
                    expected: bytes.len(),
                    got: decoded.len(),
                });
            }
            for (slot, byte) in bytes.iter_mut().rev().zip(decoded.iter().rev()) {
                *slot = *byte;
            }
        }
    }
    if bytes == [0; 32] {
        return Ok(None);
    }
    AbsoluteChainWork::from_be_bytes(bytes)
        .map(Some)
        .map_err(ParseError::ChainWork)
}

/// Convert a ZEC-denominated amount to exact zatoshis.
///
/// Amounts cross this interface as JSON floats, which cannot represent every
/// zatoshi value exactly. Rounding to the nearest zatoshi recovers the intended
/// integer for every amount within the money supply — at 21e6 ZEC the zatoshi
/// count is ~2.1e15, comfortably inside f64's 2^53 exact-integer range — so the
/// only error a round can introduce would need the validator to have sent a
/// value that is already wrong.
///
/// Prefer [`zatoshis_field`], which uses the integer field when the response
/// carries one, over calling this on a float.
pub(crate) fn zec_to_zatoshis(zec: f64) -> Result<Zatoshis, ParseError> {
    if !zec.is_finite() || zec < 0.0 {
        return Err(ParseError::Amount(format!("not a ZEC amount: {zec}")));
    }
    let zats = (zec * 1e8).round();
    if zats > u64::MAX as f64 {
        return Err(ParseError::Amount(format!(
            "ZEC amount out of range: {zec}"
        )));
    }
    Zatoshis::new(zats as u64).map_err(|e| ParseError::Amount(e.to_string()))
}

/// Read an amount, preferring an exact zatoshi field over its ZEC counterpart.
///
/// Several responses report the same amount twice — `value` in ZEC and
/// `valueZat` in zatoshis. Reading the integer avoids the float entirely; the
/// ZEC field is the fallback for validators that send only that.
pub(crate) fn zatoshis_field(
    value: &serde_json::Value,
    zat_name: &'static str,
    zec_name: &'static str,
) -> Result<Zatoshis, ParseError> {
    match opt_field(value, zat_name) {
        Some(v) => Zatoshis::new(as_u64(v)?).map_err(|e| ParseError::Amount(e.to_string())),
        None => zec_to_zatoshis(as_f64(field(value, zec_name)?)?),
    }
}

/// Parse a `getblock(height, 0)` response — hex-encoded raw block bytes.
pub(crate) fn parse_raw_block(value: &serde_json::Value) -> Result<Vec<u8>, ParseError> {
    let hex_str = value
        .as_str()
        .ok_or_else(|| ParseError::unexpected("string", value))?;
    hex::decode(hex_str).map_err(|e| ParseError::Hex(e.to_string()))
}

/// A block hash. Reversed on the wire.
pub(crate) fn parse_block_hash(value: &serde_json::Value) -> Result<BlockHash, ParseError> {
    reversed(value).map(BlockHash::from)
}

/// A `getbestblockheightandhash` reply. zebrad and Zakura send `hash` as its
/// 32 bytes in internal order, a JSON array, not hex.
pub(crate) fn parse_best_block_height_and_hash(
    value: &serde_json::Value,
) -> Result<(BlockHash, Height), ParseError> {
    let bytes = as_array(field(value, "hash")?)?
        .iter()
        .map(|byte| {
            let n = as_u64(byte)?;
            u8::try_from(n).map_err(|_| ParseError::Overflow(n))
        })
        .collect::<Result<Vec<u8>, _>>()?;
    let hash: [u8; 32] = bytes
        .try_into()
        .map_err(|b: Vec<u8>| ParseError::WrongLength {
            expected: 32,
            got: b.len(),
        })?;
    Ok((BlockHash::from(hash), as_height(field(value, "height")?)?))
}

/// The best tip from a `getblockchaininfo` reply, both from one reading.
pub(crate) fn parse_blockchain_info_tip(
    value: &serde_json::Value,
) -> Result<(BlockHash, Height), ParseError> {
    Ok((
        parse_block_hash(field(value, "bestblockhash")?)?,
        as_height(field(value, "blocks")?)?,
    ))
}

/// Parse a `getblockcount` response — integer height.
pub(crate) fn parse_height(value: &serde_json::Value) -> Result<Height, ParseError> {
    as_height(value)
}

/// Parse one pool's serialised commitment tree out of a `z_gettreestate`
/// response.
///
/// `Ok(None)` means the response carries no tree for this pool — the pool is
/// not active at this height. A tree that is present but not a hex string is a
/// malformed response and errors, rather than being reported as an inactive
/// pool: those are different facts, and conflating them would make a garbled
/// response indistinguishable from a pre-activation block.
fn parse_pool_final_state(
    value: &serde_json::Value,
    pool: &str,
) -> Result<Option<zaino_primitives::types::PoolTreestate>, ParseError> {
    value
        .get(pool)
        .and_then(|p| p.get("commitments"))
        .and_then(|c| c.get("finalState"))
        .map(|v| {
            v.as_str()
                .ok_or_else(|| ParseError::unexpected("string", v))
                .and_then(|hex_str| {
                    hex::decode(hex_str).map_err(|e| ParseError::Hex(e.to_string()))
                })
                .map(|final_state| zaino_primitives::types::PoolTreestate {
                    // `finalRoot` is not read back: older Zebras send null, and a
                    // read-state has no reply to read. Roots come from
                    // `get_commitment_tree_roots`, which every adapter answers.
                    final_root: None,
                    final_state,
                })
        })
        .transpose()
}

/// Parse a `z_gettreestate` response.
pub(crate) fn parse_treestate(value: &serde_json::Value) -> Result<Treestate, ParseError> {
    Ok(Treestate {
        block_hash: parse_block_hash(field(value, "hash")?)?,
        height: as_height(field(value, "height")?)?,
        time: as_u32(field(value, "time")?)?,
        sapling: parse_pool_final_state(value, "sapling")?,
        orchard: parse_pool_final_state(value, "orchard")?,
        ironwood: parse_pool_final_state(value, "ironwood")?,
    })
}

/// Errors from parsing RPC responses.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ParseError {
    /// Hex decoding failed.
    #[error("hex decode: {0}")]
    Hex(String),

    /// Unexpected JSON type.
    #[error("expected {expected}, got {got}")]
    UnexpectedType {
        /// What we expected.
        expected: &'static str,
        /// What we got (truncated).
        got: String,
    },

    /// Byte array wrong length.
    #[error("expected {expected} bytes, got {got}")]
    WrongLength {
        /// Expected length.
        expected: usize,
        /// Actual length.
        got: usize,
    },

    /// Value too large.
    #[error("value {0} overflows target type")]
    Overflow(u64),

    /// Reported nBits is not a valid compact difficulty encoding.
    #[error("nBits: {0}")]
    CompactDifficulty(zaino_primitives::types::CompactDifficultyError),

    /// A reported commitment tree size does not fit a [`TreeSize`].
    #[error("tree size: {0}")]
    TreeSize(#[from] TreeSizeOutOfRange),

    /// A reported `confirmations` integer encodes no state in the wire scheme.
    #[error("confirmations: {0}")]
    Confirmations(zaino_primitives::types::ConfirmationsCodecError),

    /// Height validation failed.
    #[error("invalid height: {0}")]
    Height(String),

    /// A required field was absent from the response.
    #[error("missing field `{0}`")]
    MissingField(&'static str),

    /// A monetary amount was invalid or out of range.
    #[error("invalid amount: {0}")]
    Amount(String),

    /// A transparent address string was rejected. The validator is expected to
    /// send valid addresses, so this is corrupt source data.
    #[error("invalid transparent address: {0}")]
    Address(#[from] TransparentAddressError),

    /// Block deserialization failed.
    #[error("deserialize: {0}")]
    Deserialize(String),

    /// A `chainwork` over 128 bits.
    #[error("chainwork: {0}")]
    ChainWork(zaino_primitives::types::ChainWorkBytesError),

    /// A mempool listing declared more entries than we are willing to decode.
    #[error("{kind} mempool listing too large: {len} entries > {max}")]
    ListingTooLarge {
        /// Which listing — `"txid"` or `"verbose"`.
        kind: &'static str,
        /// The entry count the validator sent.
        len: usize,
        /// The cap that was exceeded.
        max: usize,
    },
}

impl ParseError {
    fn unexpected(expected: &'static str, value: &serde_json::Value) -> Self {
        let got = format!("{value}").chars().take(64).collect();
        Self::UnexpectedType { expected, got }
    }
}

// ---------------------------------------------------------------------------
// Response parsers
// ---------------------------------------------------------------------------

/// Parse a `getchaintips` response.
pub(crate) fn parse_chain_tips(value: &serde_json::Value) -> Result<Vec<ChainTip>, ParseError> {
    as_array(value)?
        .iter()
        .map(|tip| {
            Ok(ChainTip {
                height: as_height(field(tip, "height")?)?,
                hash: parse_block_hash(field(tip, "hash")?)?,
                branch_len: as_u32(field(tip, "branchlen")?)?,
                status: parse_chain_tip_status(opt_field(tip, "status")),
            })
        })
        .collect()
}

/// Map a `getchaintips` status string onto the interface's vocabulary.
///
/// An unrecognised or absent status becomes [`ChainTipStatus::Unknown`] rather
/// than an error: a validator reporting a status this interface does not define
/// is still telling us a tip exists, and losing the whole listing over one
/// unfamiliar label would be a poor trade.
fn parse_chain_tip_status(value: Option<&serde_json::Value>) -> ChainTipStatus {
    match value.and_then(|v| v.as_str()) {
        Some("active") => ChainTipStatus::Active,
        Some("valid-fork") => ChainTipStatus::ValidFork,
        Some("valid-headers") => ChainTipStatus::ValidHeaders,
        Some("headers-only") => ChainTipStatus::HeadersOnly,
        Some("invalid") => ChainTipStatus::Invalid,
        _ => ChainTipStatus::Unknown,
    }
}

/// Parse a verbose `getblockheader` response.
pub(crate) fn parse_block_header_verbose(
    value: &serde_json::Value,
) -> Result<BlockHeaderVerbose, ParseError> {
    let (block_commitments, final_sapling_root) = header_commitments(value)?;
    Ok(BlockHeaderVerbose {
        hash: parse_block_hash(field(value, "hash")?)?,
        confirmations: as_block_confirmations(field(value, "confirmations")?)?,
        height: as_height(field(value, "height")?)?,
        version: as_u32(field(value, "version")?)?,
        merkle_root: as_merkle_root(field(value, "merkleroot")?)?,
        time: as_u32(field(value, "time")?)?,
        nonce: as_nonce(field(value, "nonce")?)?,
        solution: hex::decode(as_str(field(value, "solution")?)?)
            .map_err(|e| ParseError::Hex(e.to_string()))?,
        bits: parse_compact_difficulty(field(value, "bits")?)?,
        difficulty: as_f64(field(value, "difficulty")?)?,
        block_commitments,
        final_sapling_root,
        chainwork: opt_chainwork(value)?,
        previous_block_hash: opt_field(value, "previousblockhash")
            .map(parse_block_hash)
            .transpose()?,
        next_block_hash: opt_field(value, "nextblockhash")
            .map(parse_block_hash)
            .transpose()?,
    })
}

/// Parse the compact difficulty (`nBits`), which crosses the wire as hex.
///
/// The hex decode recovers the raw `u32`; the primitives door then applies the
/// encoding's acceptance set, so a malformed difficulty fails the parse here
/// rather than riding through the block shapes.
fn parse_compact_difficulty(value: &serde_json::Value) -> Result<CompactDifficulty, ParseError> {
    let s = as_str(value)?;
    let bits = u32::from_str_radix(s.strip_prefix("0x").unwrap_or(s), 16)
        .map_err(|e| ParseError::Hex(format!("nBits `{s}`: {e}")))?;
    CompactDifficulty::try_from_bits(bits).map_err(ParseError::CompactDifficulty)
}

/// Decode a 32-byte value written in its natural order.
fn natural(value: &serde_json::Value) -> Result<[u8; 32], ParseError> {
    let bytes = hex::decode(as_str(value)?).map_err(|e| ParseError::Hex(e.to_string()))?;
    bytes
        .try_into()
        .map_err(|b: Vec<u8>| ParseError::WrongLength {
            expected: 32,
            got: b.len(),
        })
}

/// Parse a `getinfo` response.
pub(crate) fn parse_node_info(value: &serde_json::Value) -> Result<NodeInfo, ParseError> {
    let errors = parse_health_sentinel(opt_field(value, "errors"), "no errors")?;
    Ok(NodeInfo {
        version: as_u64(field(value, "version")?)?,
        build: as_str(field(value, "build")?)?.to_owned(),
        subversion: as_str(field(value, "subversion")?)?.to_owned(),
        protocol_version: as_u32(field(value, "protocolversion")?)?,
        blocks: as_height(field(value, "blocks")?)?,
        connections: as_u64(field(value, "connections")?)?,
        difficulty: as_f64(field(value, "difficulty")?)?,
        testnet: as_bool(field(value, "testnet")?)?,
        proxy: opt_field(value, "proxy")
            .map(|v| as_str(v).map(str::to_owned))
            .transpose()?,
        pay_tx_fee: zec_to_zatoshis(as_f64(field(value, "paytxfee")?)?)?,
        relay_fee: zec_to_zatoshis(as_f64(field(value, "relayfee")?)?)?,
        // carried as sent: zebrad always sends it, the time of the last
        // logged error or of the reply
        errors_timestamp: opt_field(value, "errorstimestamp")
            .map(as_i64)
            .transpose()?,
        errors,
    })
}

/// Normalise a health field that signals "nothing wrong" with a sentinel value.
///
/// This interface reports health inconsistently — `getinfo` sends the literal
/// `"no errors"`, `getmininginfo` an empty string — so each caller passes its
/// own sentinel and consumers get a uniform `Option`.
fn parse_health_sentinel(
    value: Option<&serde_json::Value>,
    sentinel: &str,
) -> Result<Option<String>, ParseError> {
    let Some(value) = value else { return Ok(None) };
    let message = as_str(value)?;
    Ok((!message.is_empty() && message != sentinel).then(|| message.to_owned()))
}

/// Parse a `getmininginfo` response.
pub(crate) fn parse_mining_info(value: &serde_json::Value) -> Result<MiningInfo, ParseError> {
    Ok(MiningInfo {
        tip_height: as_height(field(value, "blocks")?)?,
        chain: as_str(field(value, "chain")?)?.to_owned(),
        testnet: as_bool(field(value, "testnet")?)?,
        current_block_size: opt_field(value, "currentblocksize")
            .map(as_u64)
            .transpose()?,
        current_block_tx: opt_field(value, "currentblocktx").map(as_u64).transpose()?,
        network_solution_rate: opt_field(value, "networksolps").map(as_u64).transpose()?,
        network_hash_rate: opt_field(value, "networkhashps").map(as_u64).transpose()?,
        difficulty: opt_field(value, "difficulty").map(as_f64).transpose()?,
        errors: parse_health_sentinel(opt_field(value, "errors"), "")?,
    })
}

/// Parse a `getpeerinfo` response.
pub(crate) fn parse_peer_info(value: &serde_json::Value) -> Result<Vec<PeerInfo>, ParseError> {
    as_array(value)?
        .iter()
        .map(|peer| {
            let services = as_str(field(peer, "services")?)?;
            Ok(PeerInfo {
                addr: as_str(field(peer, "addr")?)?.to_owned(),
                services: u64::from_str_radix(services, 16)
                    .map_err(|e| ParseError::Hex(format!("services `{services}`: {e}")))?,
                last_received: as_u32(field(peer, "lastrecv")?)?,
                inbound: as_bool(field(peer, "inbound")?)?,
                ban_score: as_u32(field(peer, "banscore")?)?,
                user_agent: as_str(field(peer, "subver")?)?.to_owned(),
                version: as_u32(field(peer, "version")?)?,
                connection_state: as_str(field(peer, "connection_state")?)?.to_owned(),
                ping_time: opt_field(peer, "pingtime").map(as_f64).transpose()?,
                ping_wait: opt_field(peer, "pingwait").map(as_f64).transpose()?,
            })
        })
        .collect()
}

/// Parse a `getnetworkinfo` response (zebrad 7's shape: every field present).
pub(crate) fn parse_network_info(value: &serde_json::Value) -> Result<NetworkInfo, ParseError> {
    Ok(NetworkInfo {
        version: as_u64(field(value, "version")?)?,
        subversion: as_str(field(value, "subversion")?)?.to_owned(),
        protocol_version: as_u32(field(value, "protocolversion")?)?,
        local_services: as_str(field(value, "localservices")?)?.to_owned(),
        time_offset: as_i64(field(value, "timeoffset")?)?,
        connections: as_u64(field(value, "connections")?)?,
        networks: as_array(field(value, "networks")?)?
            .iter()
            .map(|network| {
                Ok(NetworkEntry {
                    name: as_str(field(network, "name")?)?.to_owned(),
                    limited: as_bool(field(network, "limited")?)?,
                    reachable: as_bool(field(network, "reachable")?)?,
                    proxy: as_str(field(network, "proxy")?)?.to_owned(),
                    proxy_randomize_credentials: as_bool(field(
                        network,
                        "proxy_randomize_credentials",
                    )?)?,
                })
            })
            .collect::<Result<_, ParseError>>()?,
        relay_fee: zec_to_zatoshis(as_f64(field(value, "relayfee")?)?)?,
        local_addresses: as_array(field(value, "localaddresses")?)?
            .iter()
            .map(|address| {
                let port = as_u64(field(address, "port")?)?;
                Ok(LocalAddress {
                    address: as_str(field(address, "address")?)?.to_owned(),
                    port: u16::try_from(port).map_err(|_| ParseError::Overflow(port))?,
                    score: as_u32(field(address, "score")?)?,
                })
            })
            .collect::<Result<_, ParseError>>()?,
        warnings: as_str(field(value, "warnings")?)?.to_owned(),
    })
}

pub(crate) fn as_array(value: &serde_json::Value) -> Result<&Vec<serde_json::Value>, ParseError> {
    value
        .as_array()
        .ok_or_else(|| ParseError::unexpected("array", value))
}

/// Parse a `getstandardfee` response.
pub(crate) fn parse_standard_fee(value: &serde_json::Value) -> Result<StandardFee, ParseError> {
    Ok(StandardFee {
        fee_per_action: Zatoshis::new(as_u64(field(value, "standard_fee")?)?)
            .map_err(|e| ParseError::Amount(e.to_string()))?,
        version: as_u32(field(value, "version")?)?,
    })
}

/// Parse a `getblocksubsidy` response.
pub(crate) fn parse_block_subsidy(value: &serde_json::Value) -> Result<BlockSubsidy, ParseError> {
    Ok(BlockSubsidy {
        miner: zatoshis_field(value, "minerZat", "miner")?,
        founders: zatoshis_field(value, "foundersZat", "founders")?,
        funding_streams_total: zatoshis_field(
            value,
            "fundingstreamstotalZat",
            "fundingstreamstotal",
        )?,
        lockbox_total: zatoshis_field(value, "lockboxtotalZat", "lockboxtotal")?,
        total_block_subsidy: zatoshis_field(value, "totalblocksubsidyZat", "totalblocksubsidy")?,
        funding_streams: parse_optional_list(value, "fundingstreams", |s| {
            Ok(FundingStream {
                recipient: as_str(field(s, "recipient")?)?.to_owned(),
                specification: as_str(field(s, "specification")?)?.to_owned(),
                value: zatoshis_field(s, "valueZat", "value")?,
                address: opt_field(s, "address")
                    .map(|v| as_str(v).map(str::to_owned))
                    .transpose()?,
            })
        })?,
        lockbox_streams: parse_optional_list(value, "lockboxstreams", |s| {
            Ok(LockboxStream {
                recipient: as_str(field(s, "recipient")?)?.to_owned(),
                specification: as_str(field(s, "specification")?)?.to_owned(),
                value: zatoshis_field(s, "valueZat", "value")?,
            })
        })?,
    })
}

/// Parse a list field that is omitted entirely when it would be empty.
///
/// Several responses drop a list rather than sending `[]`. An absent list and
/// an empty one say the same thing here — nothing of that kind is active — so
/// both yield an empty `Vec` rather than an `Option`.
fn parse_optional_list<T>(
    value: &serde_json::Value,
    name: &'static str,
    mut parse_item: impl FnMut(&serde_json::Value) -> Result<T, ParseError>,
) -> Result<Vec<T>, ParseError> {
    match opt_field(value, name) {
        Some(list) => as_array(list)?.iter().map(&mut parse_item).collect(),
        None => Ok(Vec::new()),
    }
}

/// Parse a `gettxout` response.
///
/// `Ok(None)` is the answer for a spent or unknown outpoint: the validator
/// replies with JSON `null`, which is a real answer to "is this unspent?"
/// rather than a failure.
pub(crate) fn parse_tx_out(value: &serde_json::Value) -> Result<Option<TxOut>, ParseError> {
    if value.is_null() {
        return Ok(None);
    }
    Ok(Some(TxOut {
        best_block: parse_block_hash(field(value, "bestblock")?)?,
        confirmations: as_tx_confirmations(field(value, "confirmations")?)?,
        value: zatoshis_field(value, "valueZat", "value")?,
        coinbase: as_bool(field(value, "coinbase")?)?,
        script_pub_key: parse_script_pub_key(field(value, "scriptPubKey")?)?,
        version: as_u32(field(value, "version")?)?,
    }))
}

/// Parse a `getspentinfo` response.
///
/// `Ok(None)` means the output is unspent or unknown to the validator.
pub(crate) fn parse_spent_info(value: &serde_json::Value) -> Result<Option<SpentInfo>, ParseError> {
    if value.is_null() {
        return Ok(None);
    }
    // `inputList` names the PQ list where the spender is a PQ input, and is
    // absent for a legacy one
    let input_list = match opt_field(value, "inputList").map(as_str).transpose()? {
        None => InputList::Legacy,
        Some("pqvin") => InputList::Pq,
        Some(other) => {
            return Err(ParseError::UnexpectedType {
                expected: "`pqvin` as inputList",
                got: other.to_owned(),
            })
        }
    };
    Ok(Some(SpentInfo {
        txid: as_txid(field(value, "txid")?)?,
        index: as_u32(field(value, "index")?)?,
        input_list,
        height: as_height(field(value, "height")?)?,
    }))
}

/// Parse a `getaddressbalance` response.
pub(crate) fn parse_address_balance(
    value: &serde_json::Value,
) -> Result<AddressBalance, ParseError> {
    Ok(AddressBalance {
        balance: Zatoshis::new(as_u64(field(value, "balance")?)?)
            .map_err(|e| ParseError::Amount(e.to_string()))?,
        // A lifetime receipts flow, delivered pre-summed by the validator; not
        // supply-bounded, so it lands in the flow-sum type through its
        // boundary door rather than being rejected by the amount bound.
        received: match opt_field(value, "received") {
            Some(v) => ZatoshisFlowSum::from_summed(as_u64(v)?),
            None => ZatoshisFlowSum::from_summed(0),
        },
    })
}

/// A coin's address as a validator reports it: a legacy address, else a PQ
/// lookup address. A string that is neither fails as the legacy address it
/// is not.
pub(crate) fn coin_address(value: &serde_json::Value) -> Result<CoinAddress, ParseError> {
    let text = as_str(value)?;
    match TransparentAddress::try_new(text) {
        Ok(address) => Ok(CoinAddress::Legacy(address)),
        Err(not_legacy) => PqLookupAddress::parse_reported(text)
            .map(CoinAddress::Pq)
            .map_err(|_| not_legacy.into()),
    }
}

/// A PQ lookup address as a validator reports it.
fn pq_lookup(value: &serde_json::Value) -> Result<PqLookupAddress, ParseError> {
    let text = as_str(value)?;
    PqLookupAddress::parse_reported(text).map_err(|_| ParseError::UnexpectedType {
        expected: "a PQ lookup address",
        got: text.chars().take(64).collect(),
    })
}

/// What a `getaddressutxos` entry is locked to: its script, or for a PQ coin
/// (reported under its lookup address with an empty script) the lock the
/// address names.
fn utxo_lock(address: &CoinAddress, script: Vec<u8>) -> Result<TransparentLock, ParseError> {
    match address {
        CoinAddress::Legacy(_) => Ok(TransparentLock::Script(Script::new(script))),
        CoinAddress::Pq(lookup) if script.is_empty() => Ok(TransparentLock::Pq(lookup.lock())),
        CoinAddress::Pq(_) => Err(ParseError::UnexpectedType {
            expected: "an empty script for a PQ coin",
            got: format!("{} script bytes", script.len()),
        }),
    }
}

/// Parse a `getaddressdeltas` response.
pub(crate) fn parse_address_deltas(
    value: &serde_json::Value,
) -> Result<Vec<AddressDelta>, ParseError> {
    as_array(value)?
        .iter()
        .map(|d| {
            Ok(AddressDelta {
                satoshis: SignedZatoshis::try_new(as_i64(field(d, "satoshis")?)?)
                    .map_err(|e| ParseError::Amount(e.to_string()))?,
                txid: as_txid(field(d, "txid")?)?,
                index: as_u32(field(d, "index")?)?,
                height: as_height(field(d, "height")?)?,
                address: coin_address(field(d, "address")?)?,
                // the legacy full node emits `blockindex`; a validator that does not is
                // reported as not knowing it rather than as position zero.
                block_index: match opt_field(d, "blockindex") {
                    Some(v) => Some(as_u32(v)?),
                    None => None,
                },
            })
        })
        .collect()
}

/// Parse a `getaddressutxos` response.
pub(crate) fn parse_address_utxos(value: &serde_json::Value) -> Result<Vec<Utxo>, ParseError> {
    as_array(value)?
        .iter()
        .map(|u| {
            let address = coin_address(field(u, "address")?)?;
            let script = hex::decode(as_str(field(u, "script")?)?)
                .map_err(|e| ParseError::Hex(e.to_string()))?;
            Ok(Utxo {
                lock: utxo_lock(&address, script)?,
                address,
                txid: as_txid(field(u, "txid")?)?,
                output_index: as_u32(field(u, "outputIndex")?)?,
                satoshis: Zatoshis::new(as_u64(field(u, "satoshis")?)?)
                    .map_err(|e| ParseError::Amount(e.to_string()))?,
                height: as_height(field(u, "height")?)?,
            })
        })
        .collect()
}

/// Parse a list of hex txids, as returned by `getrawmempool` and
/// `getaddresstxids`.
pub(crate) fn parse_txids(value: &serde_json::Value) -> Result<Vec<TransactionId>, ParseError> {
    as_array(value)?.iter().map(as_txid).collect()
}

/// Maximum number of entries accepted from one mempool listing, verbose or txid.
///
/// A ZIP-401-bounded validator cannot hold anything close to this — the cost
/// floor of 10,000 bytes per transaction caps an 80 MB mempool at roughly 8,000
/// entries — so this only ever trips on a validator that is compromised,
/// misconfigured, or impersonated.
///
/// It is a belt on top of `zaino_rpc::MAX_RESPONSE_BYTES`, which bounds the
/// response *bytes* but alone would still admit several hundred thousand txids,
/// each of which a consumer would then turn into a raw-transaction fetch.
pub(crate) const MAX_MEMPOOL_LISTING_ENTRIES: usize = 1_000_000;

/// Reject an over-cap mempool listing on its declared entry count, before any
/// entry is decoded.
///
/// Checking the count rather than the decoded set is the point: it bounds the
/// parse's peak allocation and, upstream, stops a pathological listing from
/// driving a million raw-transaction fetches.
fn enforce_listing_cap(kind: &'static str, len: usize) -> Result<(), ParseError> {
    if len > MAX_MEMPOOL_LISTING_ENTRIES {
        return Err(ParseError::ListingTooLarge {
            kind,
            len,
            max: MAX_MEMPOOL_LISTING_ENTRIES,
        });
    }
    Ok(())
}

/// Parse a `getrawmempool` response, under the mempool listing cap.
///
/// Separate from [`parse_txids`] because that also serves `getaddresstxids`,
/// where this bound has no meaning.
pub(crate) fn parse_mempool_txids(
    value: &serde_json::Value,
) -> Result<Vec<TransactionId>, ParseError> {
    let entries = as_array(value)?;
    enforce_listing_cap("txid", entries.len())?;
    entries.iter().map(as_txid).collect()
}

/// Parse a `getrawmempool verbose` response: a map of txid to `{ height, time }`.
///
/// Zebra reports far more per entry (fee, size, descendant stats); everything
/// beyond the entry height and time is ignored, because nothing Zaino serves is
/// derived from it and parsing a field commits us to its shape.
pub(crate) fn parse_mempool_metadata(
    value: &serde_json::Value,
) -> Result<Vec<MempoolTxMeta>, ParseError> {
    let entries = value
        .as_object()
        .ok_or_else(|| ParseError::unexpected("object", value))?;
    enforce_listing_cap("verbose", entries.len())?;

    entries
        .iter()
        .map(|(txid_hex, meta)| {
            Ok(MempoolTxMeta {
                txid: as_txid(&serde_json::Value::String(txid_hex.clone()))?,
                entry_height: as_height(field(meta, "height")?)?,
                // Absent rather than an error: the entry height is what Zaino
                // acts on, and a validator that omits the timestamp is still
                // giving a usable answer.
                entry_time: opt_field(meta, "time").map(as_i64).transpose()?,
            })
        })
        .collect()
}

/// Parse a `getrawmempool verbose` response whole, for serving: every field
/// of every entry, as zebrad and Zakura write them (`fee` and `modifiedfee`
/// in ZEC, `descendantfees` in zatoshis).
pub(crate) fn parse_mempool_verbose(
    value: &serde_json::Value,
) -> Result<Vec<MempoolEntryVerbose>, ParseError> {
    let entries = value
        .as_object()
        .ok_or_else(|| ParseError::unexpected("object", value))?;
    enforce_listing_cap("verbose", entries.len())?;

    entries
        .iter()
        .map(|(txid_hex, entry)| {
            Ok(MempoolEntryVerbose {
                txid: as_txid(&serde_json::Value::String(txid_hex.clone()))?,
                size: as_u64(field(entry, "size")?)?,
                fee: zec_to_zatoshis(as_f64(field(entry, "fee")?)?)?,
                modified_fee: zec_to_zatoshis(as_f64(field(entry, "modifiedfee")?)?)?,
                time: as_i64(field(entry, "time")?)?,
                height: as_height(field(entry, "height")?)?,
                descendant_count: as_u64(field(entry, "descendantcount")?)?,
                descendant_size: as_u64(field(entry, "descendantsize")?)?,
                descendant_fees: Zatoshis::new(as_u64(field(entry, "descendantfees")?)?)
                    .map_err(|e| ParseError::Amount(e.to_string()))?,
                depends: as_array(field(entry, "depends")?)?
                    .iter()
                    .map(as_txid)
                    .collect::<Result<_, _>>()?,
            })
        })
        .collect()
}

/// Parse a `getrawtransaction(txid, 0)` response: a bare hex string.
pub(crate) fn parse_raw_transaction(value: &serde_json::Value) -> Result<Vec<u8>, ParseError> {
    hex::decode(as_str(value)?).map_err(|e| ParseError::Hex(e.to_string()))
}

/// Parse a `z_getsubtreesbyindex` response.
pub(crate) fn parse_subtree_roots(
    value: &serde_json::Value,
) -> Result<Vec<SubtreeRoot>, ParseError> {
    parse_optional_list(value, "subtrees", |s| {
        Ok(SubtreeRoot {
            root: as_tree_root(field(s, "root")?)?,
            end_height: as_height(field(s, "end_height")?)?,
        })
    })
}

/// What a verbose `getblock` reply says about the trees: the block's hash and
/// the Sapling and Orchard roots with their sizes. Ironwood's root is not in
/// that reply.
pub(crate) struct BlockTreeRoots {
    pub(crate) hash: BlockHash,
    pub(crate) sapling: Option<TreeRootInfo>,
    pub(crate) orchard: Option<TreeRootInfo>,
}

/// Sapling and Orchard roots from a verbose `getblock` reply, with sizes from
/// its `trees`. Zebra writes `finalsaplingroot` reversed and
/// `finalorchardroot` natural; both come out natural here, the order the
/// hashed frontier yields. A pool missing its root or size is `None`, left
/// for `z_gettreestate`.
pub(crate) fn parse_block_tree_roots(
    value: &serde_json::Value,
) -> Result<BlockTreeRoots, ParseError> {
    let trees = opt_field(value, "trees");
    let size = |pool: &'static str| -> Result<Option<TreeSize>, ParseError> {
        trees
            .and_then(|trees| opt_field(trees, pool))
            .and_then(|tree| opt_field(tree, "size"))
            .map(|size| Ok(TreeSize::try_from(as_u64(size)?)?))
            .transpose()
    };
    let sapling = match (header_commitments(value)?.1, size("sapling")?) {
        (Some(root), Some(size)) => Some(TreeRootInfo { root, size }),
        _ => None,
    };
    let orchard = match (opt_field(value, "finalorchardroot"), size("orchard")?) {
        (Some(root), Some(size)) => Some(TreeRootInfo {
            root: as_tree_root(root)?,
            size,
        }),
        _ => None,
    };
    Ok(BlockTreeRoots {
        hash: parse_block_hash(field(value, "hash")?)?,
        sapling,
        orchard,
    })
}

/// Completes `block` from the `z_gettreestate` reply for the same block:
/// Ironwood always, Sapling and Orchard only where the block reply had none.
/// Those are hashed from the serialised `finalState` frontier, which also
/// gives the size; `finalRoot` is never read, since Zebra sends none. A pool
/// with no `finalState` is not active at the block: absent. Hashing
/// a frontier to its root is the expensive step, so it runs only here.
pub(crate) fn complete_tree_roots(
    block: BlockTreeRoots,
    value: &serde_json::Value,
) -> Result<TreeRoots, ParseError> {
    let hash = parse_block_hash(field(value, "hash")?)?;
    if hash != block.hash {
        return Err(ParseError::Deserialize(format!(
            "z_gettreestate answered for block {hash}, not {}",
            block.hash
        )));
    }
    Ok(TreeRoots {
        sapling: match block.sapling {
            Some(sapling) => Some(sapling),
            None => {
                pool_root::<sapling_crypto::Node>(opt_field(value, "sapling"), |r| r.to_bytes())?
            }
        },
        orchard: match block.orchard {
            Some(orchard) => Some(orchard),
            None => {
                pool_root::<zebra_chain::orchard::tree::Node>(opt_field(value, "orchard"), |r| {
                    r.to_repr()
                })?
            }
        },
        ironwood: pool_root::<zebra_chain::orchard::tree::Node>(
            opt_field(value, "ironwood"),
            |r| r.to_repr(),
        )?,
    })
}

/// The serialised tree for one pool, if the response carries that pool at all.
fn pool_final_state(pool: Option<&serde_json::Value>) -> Result<Option<Vec<u8>>, ParseError> {
    let Some(pool) = pool else { return Ok(None) };
    let Some(commitments) = opt_field(pool, "commitments") else {
        return Ok(None);
    };
    match opt_field(commitments, "finalState") {
        Some(state) => Ok(Some(
            hex::decode(as_str(state)?).map_err(|e| ParseError::Hex(e.to_string()))?,
        )),
        // no tree: the pool is not active at this block (zebrad and zcashd
        // both send an active pool's tree, empty included)
        None => Ok(None),
    }
}

/// Read one pool's final-state tree and turn its root into a [`TreeRootInfo`].
///
/// The pools differ only in the tree node type `N` and in how that node's root
/// is turned into its 32 bytes, so `root_bytes` supplies that last step per
/// pool (`Node::to_bytes` for Sapling, `Node::to_repr` for Orchard/Ironwood).
fn pool_root<N>(
    pool: Option<&serde_json::Value>,
    root_bytes: impl FnOnce(N) -> [u8; 32],
) -> Result<Option<TreeRootInfo>, ParseError>
where
    N: incrementalmerkletree::Hashable + Clone + zcash_primitives::merkle_tree::HashSer,
{
    let Some(bytes) = pool_final_state(pool)? else {
        return Ok(None);
    };
    let tree = read_tree::<N>(&bytes)?;
    Ok(Some(TreeRootInfo {
        root: TreeRoot::new(root_bytes(tree.root())),
        size: tree_size(tree.size())?,
    }))
}

/// Deserialise a note commitment tree, treating empty bytes as an empty tree.
fn read_tree<N>(bytes: &[u8]) -> Result<CommitmentTree<N, 32>, ParseError>
where
    N: incrementalmerkletree::Hashable + Clone + zcash_primitives::merkle_tree::HashSer,
{
    if bytes.is_empty() {
        return Ok(CommitmentTree::empty());
    }
    zcash_primitives::merkle_tree::read_commitment_tree(bytes)
        .map_err(|e| ParseError::Deserialize(format!("note commitment tree: {e}")))
}

/// The network named by a `getblockchaininfo` response's BIP70 `chain`.
pub(crate) fn parse_network(value: &serde_json::Value) -> Result<Network, ParseError> {
    match as_str(field(value, "chain")?)? {
        "main" => Ok(Network::Mainnet),
        "test" => Ok(Network::PubTestnet),
        "regtest" => Ok(Network::Regtest),
        other => Err(ParseError::UnexpectedType {
            expected: "chain main, test or regtest",
            got: other.to_owned(),
        }),
    }
}

/// Parse a `getblockchaininfo` response.
///
/// Zaino adopts [`BlockchainInfo::upgrades`] as its activation schedule, so a
/// malformed upgrade entry fails the whole parse rather than being skipped: a
/// silently short schedule would put Zaino on different consensus rules from
/// its validator.
pub(crate) fn parse_blockchain_info(
    value: &serde_json::Value,
) -> Result<BlockchainInfo, ParseError> {
    let consensus = field(value, "consensus")?;
    Ok(BlockchainInfo {
        chain: as_str(field(value, "chain")?)?.to_owned(),
        blocks: as_height(field(value, "blocks")?)?,
        headers: as_height(field(value, "headers")?)?,
        estimated_height: as_height(field(value, "estimatedheight")?)?,
        best_block_hash: parse_block_hash(field(value, "bestblockhash")?)?,
        difficulty: as_f64(field(value, "difficulty")?)?,
        verification_progress: as_f64(field(value, "verificationprogress")?)?,
        chain_work: opt_chainwork(value)?,
        pruned: as_bool(field(value, "pruned")?)?,
        size_on_disk: as_u64(field(value, "size_on_disk")?)?,
        commitments: as_u64(field(value, "commitments")?)?,
        chain_supply: parse_value_pool(field(value, "chainSupply")?)?,
        value_pools: parse_optional_list(value, "valuePools", parse_value_pool)?,
        nsm_value_balance: opt_field(value, "nsmValueBalance")
            .map(parse_value_pool)
            .transpose()?,
        nsm_value_balance_zat: opt_field(value, "nsmValueBalanceZat")
            .map(|zats| {
                SignedZatoshis::try_new(as_i64(zats)?)
                    .map_err(|e| ParseError::Amount(e.to_string()))
            })
            .transpose()?,
        shielded_pool_freezes: opt_field(value, "shieldedPoolFreezes")
            .map(parse_shielded_pool_freezes)
            .transpose()?,
        upgrades: parse_upgrades(opt_field(value, "upgrades"))?,
        consensus: ConsensusBranchIds {
            chain_tip: parse_branch_id(field(consensus, "chaintip")?)?,
            next_block: parse_branch_id(field(consensus, "nextblock")?)?,
        },
    })
}

fn parse_branch_id(value: &serde_json::Value) -> Result<ConsensusBranchId, ParseError> {
    let s = as_str(value)?;
    u32::from_str_radix(s.strip_prefix("0x").unwrap_or(s), 16)
        .map(ConsensusBranchId::new)
        .map_err(|e| ParseError::Hex(format!("consensus branch id `{s}`: {e}")))
}

fn parse_value_pool(value: &serde_json::Value) -> Result<ValuePoolBalance, ParseError> {
    Ok(ValuePoolBalance {
        // the validator omits the id of the pool that has none (`chainSupply`)
        id: opt_field(value, "id")
            .map(|v| as_str(v).map(str::to_owned))
            .transpose()?
            .unwrap_or_default(),
        chain_value: zatoshis_field(value, "chainValueZat", "chainValue")?,
        monitored: as_bool(field(value, "monitored")?)?,
        value_delta: opt_field(value, "valueDeltaZat")
            .map(as_i64)
            .transpose()?
            .map(SignedZatoshis::try_new)
            .transpose()
            .map_err(|e| ParseError::Amount(e.to_string()))?,
    })
}

/// Parse `shieldedPoolFreezes`, an object keyed by pool name.
fn parse_shielded_pool_freezes(
    value: &serde_json::Value,
) -> Result<Vec<ShieldedPoolFreeze>, ParseError> {
    value
        .as_object()
        .ok_or_else(|| ParseError::unexpected("object", value))?
        .iter()
        .map(|(pool, freeze)| {
            Ok(ShieldedPoolFreeze {
                pool: pool.clone(),
                height: as_height(field(freeze, "height")?)?,
                source: as_str(field(freeze, "source")?)?.to_owned(),
            })
        })
        .collect()
}

/// Parse the network upgrade schedule, keyed on disk by consensus branch id.
///
/// The branch id is the map key rather than a field, so it is read from there
/// and carried into each entry — it is the upgrade's protocol identity, whereas
/// the name is only a label.
fn parse_upgrades(
    value: Option<&serde_json::Value>,
) -> Result<Vec<NetworkUpgradeInfo>, ParseError> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let map = value
        .as_object()
        .ok_or_else(|| ParseError::unexpected("object", value))?;

    map.iter()
        .map(|(branch_id, info)| {
            Ok(NetworkUpgradeInfo {
                branch_id: parse_branch_id(&serde_json::Value::String(branch_id.clone()))?,
                name: as_str(field(info, "name")?)?.to_owned(),
                activation_height: as_height(field(info, "activationheight")?)?,
                status: match as_str(field(info, "status")?)? {
                    "active" => NetworkUpgradeStatus::Active,
                    "pending" => NetworkUpgradeStatus::Pending,
                    "disabled" => NetworkUpgradeStatus::Disabled,
                    other => {
                        return Err(ParseError::Amount(format!(
                            "unknown network upgrade status `{other}`"
                        )))
                    }
                },
            })
        })
        .collect()
}

/// One pool's cumulative tree size from the `trees` object.
///
/// Absent means the pool is not active at this block, which is a size of zero
/// rather than unknown — a pool with no activation has committed no notes.
fn pool_tree_size(
    trees: Option<&serde_json::Value>,
    pool: &str,
) -> Result<Option<TreeSize>, ParseError> {
    let Some(size) = trees
        .and_then(|t| t.get(pool))
        .and_then(|p| opt_field(p, "size"))
    else {
        return Ok(None);
    };
    Ok(Some(TreeSize::try_from(as_u64(size)?)?))
}

/// A deserialised tree's `usize` note count, as a [`TreeSize`].
fn tree_size(count: usize) -> Result<TreeSize, ParseError> {
    let count = u64::try_from(count)
        .map_err(|_| ParseError::Deserialize(format!("tree size {count} does not fit u64")))?;
    Ok(TreeSize::try_from(count)?)
}

/// Parse a `getblockdeltas` response.
pub(crate) fn parse_block_deltas(value: &serde_json::Value) -> Result<BlockDeltas, ParseError> {
    Ok(BlockDeltas {
        hash: parse_block_hash(field(value, "hash")?)?,
        confirmations: as_block_confirmations(field(value, "confirmations")?)?,
        size: as_u64(field(value, "size")?)?,
        height: as_height(field(value, "height")?)?,
        version: as_u32(field(value, "version")?)?,
        merkle_root: as_merkle_root(field(value, "merkleroot")?)?,
        time: as_u32(field(value, "time")?)?,
        median_time: as_u32(field(value, "mediantime")?)?,
        nonce: as_nonce(field(value, "nonce")?)?,
        bits: parse_compact_difficulty(field(value, "bits")?)?,
        difficulty: as_f64(field(value, "difficulty")?)?,
        chainwork: opt_chainwork(value)?,
        previous_block_hash: opt_field(value, "previousblockhash")
            .map(parse_block_hash)
            .transpose()?,
        next_block_hash: opt_field(value, "nextblockhash")
            .map(parse_block_hash)
            .transpose()?,
        deltas: parse_optional_list(value, "deltas", |d| {
            Ok(BlockDelta {
                txid: as_txid(field(d, "txid")?)?,
                index: as_u32(field(d, "index")?)?,
                inputs: parse_optional_list(d, "inputs", |i| {
                    Ok(InputDelta {
                        address: TransparentAddress::try_new(as_str(field(i, "address")?)?)?,
                        satoshis: SignedZatoshis::try_new(as_i64(field(i, "satoshis")?)?)
                            .map_err(|e| ParseError::Amount(e.to_string()))?,
                        index: as_u32(field(i, "index")?)?,
                        prev_txid: as_txid(field(i, "prevtxid")?)?,
                        prev_output: as_u32(field(i, "prevout")?)?,
                    })
                })?,
                outputs: parse_optional_list(d, "outputs", |o| {
                    Ok(OutputDelta {
                        address: TransparentAddress::try_new(as_str(field(o, "address")?)?)?,
                        satoshis: Zatoshis::new(as_u64(field(o, "satoshis")?)?)
                            .map_err(|e| ParseError::Amount(e.to_string()))?,
                        index: as_u32(field(o, "index")?)?,
                    })
                })?,
                // Zaino's own shape (no validator serves the method past NU8)
                pq_inputs: parse_optional_list(d, "pqinputs", |i| {
                    Ok(PqInputDelta {
                        address: pq_lookup(field(i, "address")?)?,
                        satoshis: SignedZatoshis::try_new(as_i64(field(i, "satoshis")?)?)
                            .map_err(|e| ParseError::Amount(e.to_string()))?,
                        index: as_u32(field(i, "index")?)?,
                        prev_txid: as_txid(field(i, "prevtxid")?)?,
                        prev_output: as_u32(field(i, "prevout")?)?,
                    })
                })?,
                pq_outputs: parse_optional_list(d, "pqoutputs", |o| {
                    Ok(PqOutputDelta {
                        address: pq_lookup(field(o, "address")?)?,
                        satoshis: Zatoshis::new(as_u64(field(o, "satoshis")?)?)
                            .map_err(|e| ParseError::Amount(e.to_string()))?,
                        index: as_u32(field(o, "index")?)?,
                    })
                })?,
            })
        })?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A float is the one nearest the validator's text, to the last bit:
    /// Testnet difficulties at 4,727,361 and 4,734,000, and the largest
    /// amount below the supply, which is read to the zatoshi.
    #[test]
    fn floats_are_read_exactly() {
        let read = |text: &str| {
            let value = serde_json::from_str(text).expect("a JSON number");
            as_f64(&value).expect("a float")
        };
        for text in [
            "29455.532808169446",
            "3793.5972866026004",
            "20999999.99999999",
        ] {
            let exact: f64 = text.parse().expect("a float");
            assert_eq!(read(text).to_bits(), exact.to_bits(), "{text}");
        }
        let largest = zec_to_zatoshis(read("20999999.99999999")).expect("in range");
        assert_eq!(u64::from(largest), 2_099_999_999_999_999);
    }

    /// A PQ coin is reported under its lookup address with an empty script,
    /// and is read as the lock the address names; a legacy coin keeps its
    /// script; a PQ coin with a script, or an address of neither kind, is
    /// refused.
    #[test]
    fn utxos_of_both_kinds_parse() {
        let key = zaino_primitives::types::PqKey {
            scheme: 1,
            commitment: [3; 32],
        };
        let lookup = PqLookupAddress::from_key(key, Network::Mainnet).expect("encodes");
        let legacy = "t1Hsc1LR8yKnbbe3twRp88p6vFfC5t7DLbs";
        let entry = |address: &str, script: &str| {
            json!([{
                "address": address, "txid": "11".repeat(32), "outputIndex": 2,
                "script": script, "satoshis": 7, "height": 9,
            }])
        };

        let pq = parse_address_utxos(&entry(lookup.as_str(), "")).expect("PQ coin parses");
        assert_eq!(pq[0].address, CoinAddress::Pq(lookup.clone()));
        assert_eq!(pq[0].lock, TransparentLock::Pq(lookup.lock()));

        let coin = parse_address_utxos(&entry(legacy, "76a9")).expect("legacy coin parses");
        assert_eq!(
            coin[0].lock,
            TransparentLock::Script(Script::new(vec![0x76, 0xa9]))
        );

        assert!(parse_address_utxos(&entry(lookup.as_str(), "76a9")).is_err());
        assert!(parse_address_utxos(&entry("neither", "")).is_err());
    }

    /// Pins zebrad's `getstandardfee` shape: integer zatoshis under
    /// `standard_fee`, and the estimator `version`.
    #[test]
    fn standard_fee_parses_zebrad_shape() {
        let value = json!({ "standard_fee": 1000, "version": 0 });

        assert_eq!(
            parse_standard_fee(&value).expect("zebrad shape parses"),
            StandardFee {
                fee_per_action: Zatoshis::new(1000).expect("in range"),
                version: 0,
            }
        );
        assert!(parse_standard_fee(&json!({ "version": 0 })).is_err());
    }

    /// Pins zebrad 7's `getnetworkinfo` shape: the relay fee's ZEC float as
    /// exact zatoshis (1e-6 ZEC = 100 zat); a missing field is refused.
    #[test]
    fn network_info_parses_zebrad_shape() {
        let mut value = json!({
            "version": 7_000_050,
            "subversion": "/Zebra:7.0.0/",
            "protocolversion": 170_160,
            "localservices": "0000000000000001",
            "timeoffset": 0,
            "connections": 44,
            "networks": [
                {"name": "ipv4", "limited": false, "reachable": true, "proxy": "", "proxy_randomize_credentials": false},
                {"name": "onion", "limited": false, "reachable": false, "proxy": "", "proxy_randomize_credentials": false}
            ],
            "relayfee": 1e-6,
            "localaddresses": [{"address": "203.0.113.1", "port": 8233, "score": 2}],
            "warnings": ""
        });
        let info = parse_network_info(&value).expect("zebrad shape parses");
        assert_eq!(
            (
                info.version,
                info.subversion.as_str(),
                info.protocol_version
            ),
            (7_000_050, "/Zebra:7.0.0/", 170_160)
        );
        assert_eq!((info.time_offset, info.connections), (0, 44));
        assert_eq!(info.networks.len(), 2);
        assert!(!info.networks[1].reachable);
        assert_eq!(info.relay_fee, Zatoshis::new(100).expect("in range"));
        assert_eq!(
            info.local_addresses,
            vec![LocalAddress {
                address: "203.0.113.1".to_owned(),
                port: 8233,
                score: 2
            }]
        );
        value.as_object_mut().expect("an object").remove("warnings");
        assert!(parse_network_info(&value).is_err());
    }

    /// A value whose reversal is unmistakable: it reads one way forwards and
    /// another backwards, so a mirrored decode cannot pass by coincidence.
    const ASYMMETRIC_HEX: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddee01";

    fn asymmetric_bytes() -> [u8; 32] {
        let mut bytes = [0u8; 32];
        hex::decode_to_slice(ASYMMETRIC_HEX, &mut bytes).expect("valid fixture");
        bytes
    }

    fn reversed_bytes() -> [u8; 32] {
        let mut bytes = asymmetric_bytes();
        bytes.reverse();
        bytes
    }

    /// Byte order is a property of each domain type, and getting it wrong
    /// mirrors a value silently rather than failing. These assertions are the
    /// only thing standing between a mistyped constructor and a wrong hash, so
    /// they pin every 32-byte type this module decodes.
    ///
    /// The expected directions are taken from zebra's own serde: `block::Hash`
    /// and `merkle::Root` implement `FromHex` by reversing, while the plain
    /// `[u8; 32]` header fields do not.
    #[test]
    fn hashes_and_merkle_roots_are_reversed_on_the_wire() {
        let value = json!(ASYMMETRIC_HEX);

        assert_eq!(
            <[u8; 32]>::from(parse_block_hash(&value).expect("block hash")),
            reversed_bytes()
        );
        assert_eq!(
            <[u8; 32]>::from(as_txid(&value).expect("txid")),
            reversed_bytes()
        );
        assert_eq!(
            as_merkle_root(&value).expect("merkle root"),
            MerkleRoot::from(reversed_bytes())
        );
    }

    /// zebrad's `get_block_header`: the nonce and `finalsaplingroot` reversed;
    /// `blockcommitments` reversed from Sapling, the header's bytes before
    /// it, where the root is all zeros and is no root.
    #[test]
    fn header_fields_follow_zebrads_orders() {
        let value = json!(ASYMMETRIC_HEX);
        assert_eq!(
            as_tree_root(&value).expect("tree root"),
            TreeRoot::new(asymmetric_bytes())
        );
        assert_eq!(as_nonce(&value).expect("nonce"), reversed_bytes());

        let sapling = json!({
            "blockcommitments": ASYMMETRIC_HEX,
            "finalsaplingroot": ASYMMETRIC_HEX,
        });
        assert_eq!(
            header_commitments(&sapling).expect("parsed"),
            (
                Some(BlockCommitments::from(reversed_bytes())),
                Some(TreeRoot::new(reversed_bytes()))
            )
        );
        let before = json!({
            "blockcommitments": ASYMMETRIC_HEX,
            "finalsaplingroot": "00".repeat(32),
        });
        assert_eq!(
            header_commitments(&before).expect("parsed"),
            (Some(BlockCommitments::from(asymmetric_bytes())), None)
        );
    }

    /// zcashd's 64-digit hex is read; absent, and zebrad's `0`, are none; a
    /// value over 128 bits is refused.
    #[test]
    fn chainwork_is_read_when_sent() {
        let work = |value: serde_json::Value| opt_chainwork(&json!({ "chainwork": value }));
        let expected = AbsoluteChainWork::new(
            core::num::NonZeroU128::new(0x0102_0304).expect("nonzero literal"),
        );
        assert_eq!(
            work(json!(format!("{:064x}", 0x0102_0304))).expect("parsed"),
            Some(expected)
        );
        assert_eq!(work(json!("01020304")).expect("parsed"), Some(expected));
        assert_eq!(work(json!(0)).expect("parsed"), None);
        assert_eq!(work(json!("00".repeat(32))).expect("parsed"), None);
        assert_eq!(opt_chainwork(&json!({})).expect("parsed"), None);
        assert!(matches!(
            work(json!("01".repeat(32))),
            Err(ParseError::ChainWork(_))
        ));
    }

    /// A reported tree size is accepted up to `u32::MAX` and a full depth-32
    /// tree (`2^32`) is refused at parse rather than stored as a wrapped value
    /// (issue #549).
    #[test]
    fn tree_size_past_u32_is_refused() {
        let trees = |size: u64| json!({ "sapling": { "size": size } });

        let max = u64::from(u32::MAX);
        assert_eq!(
            pool_tree_size(Some(&trees(max)), "sapling").expect("u32::MAX fits"),
            Some(TreeSize::from(u32::MAX))
        );
        // a pool the validator left out is not a pool of size zero
        let listed = |trees: Option<&serde_json::Value>, pool| {
            pool_tree_size(trees, pool).expect("in range")
        };
        assert_eq!(listed(Some(&trees(0)), "ironwood"), None);
        assert_eq!(listed(Some(&trees(0)), "sapling"), Some(TreeSize::ZERO));
        assert_eq!(listed(None, "sapling"), None);

        let full = 1_u64 << 32;
        assert!(matches!(
            pool_tree_size(Some(&trees(full)), "sapling"),
            Err(ParseError::TreeSize(TreeSizeOutOfRange { got })) if got == full
        ));
    }

    /// The health sentinels differ per method, and both must read as "healthy"
    /// rather than reaching a consumer as a message it would display.
    #[test]
    fn health_sentinels_normalise_to_none() {
        assert_eq!(
            parse_health_sentinel(Some(&json!("no errors")), "no errors").unwrap(),
            None
        );
        assert_eq!(parse_health_sentinel(Some(&json!("")), "").unwrap(), None);
        assert_eq!(parse_health_sentinel(None, "no errors").unwrap(), None);
        assert_eq!(
            parse_health_sentinel(Some(&json!("disk full")), "no errors").unwrap(),
            Some("disk full".to_owned())
        );
    }

    /// zebrad's `getpeerinfo` entry is carried whole (#35); the ping fields
    /// are absent until a ping completes.
    #[test]
    fn getpeerinfo_carries_zebrads_fields() {
        let reply = json!([{
            "addr": "1.2.3.4:8233", "services": "0000000000000401", "lastrecv": 9,
            "inbound": true, "banscore": 2, "subver": "/Zebra:2.1.0/", "version": 170_140,
            "connection_state": "connected", "pingwait": 0.5,
        }]);
        let peers = parse_peer_info(&reply).expect("parses");
        assert_eq!(
            peers,
            vec![PeerInfo {
                addr: "1.2.3.4:8233".to_owned(),
                services: 0x401,
                last_received: 9,
                inbound: true,
                ban_score: 2,
                user_agent: "/Zebra:2.1.0/".to_owned(),
                version: 170_140,
                connection_state: "connected".to_owned(),
                ping_time: None,
                ping_wait: Some(0.5),
            }]
        );
    }

    /// zebrad always sends `errorstimestamp`: carried with a healthy reply
    /// too (#30).
    #[test]
    fn getinfo_carries_the_errors_timestamp_when_healthy() {
        let reply = json!({
            "version": 1, "build": "b", "subversion": "/s/", "protocolversion": 1,
            "blocks": 1, "connections": 0, "difficulty": 1.0, "testnet": true,
            "paytxfee": 0.0, "relayfee": 0.0,
            "errors": "no errors", "errorstimestamp": 1_700_000_000i64,
        });
        let info = parse_node_info(&reply).expect("parses");
        assert_eq!(info.errors, None);
        assert_eq!(info.errors_timestamp, Some(1_700_000_000));
    }

    /// The exact zatoshi field wins over its ZEC twin, so no amount is routed
    /// through a float when the validator already sent an integer.
    #[test]
    fn amounts_prefer_the_exact_integer_field() {
        let both = json!({ "value": 1.0, "valueZat": 99_999_999u64 });
        assert_eq!(
            zatoshis_field(&both, "valueZat", "value").expect("integer field"),
            Zatoshis::new(99_999_999).expect("valid")
        );

        let zec_only = json!({ "value": 1.5 });
        assert_eq!(
            zatoshis_field(&zec_only, "valueZat", "value").expect("zec fallback"),
            Zatoshis::new(150_000_000).expect("valid")
        );
    }

    const TREESTATE_HASH: &str = "0000000000000000000000000000000000000000000000000000000000000001";

    /// A block reply that carries nothing about trees: every pool falls back
    /// to `z_gettreestate`.
    fn bare_block() -> BlockTreeRoots {
        parse_block_tree_roots(&json!({ "hash": TREESTATE_HASH })).expect("a hash is enough")
    }

    /// `z_gettreestate` reports neither a root nor a size — zebra sends
    /// `finalRoot: null` and there is no `finalSize` field — so both are
    /// derived from the serialised tree in `finalState`. Reading the nominal
    /// fields instead would report every pool as inactive against every Zebra
    /// node, which is what this pins against.
    #[test]
    fn tree_roots_are_derived_from_final_state_not_read_from_fields() {
        // A pool present but with no commitments yet: an empty tree, which has
        // a well-defined root, not an absent pool.
        let empty_pools = json!({
            "hash": TREESTATE_HASH,
            "sapling": { "commitments": { "finalState": "" } },
            "orchard": { "commitments": { "finalState": "" } },
        });

        let roots = complete_tree_roots(bare_block(), &empty_pools).expect("empty trees are valid");

        let sapling = roots.sapling.expect("sapling pool present");
        assert_eq!(
            sapling.size,
            TreeSize::ZERO,
            "an empty tree holds no commitments"
        );
        let orchard = roots.orchard.expect("orchard pool present");
        assert_eq!(orchard.size, TreeSize::ZERO);
        assert!(
            roots.ironwood.is_none(),
            "a pool absent from the response stays absent"
        );
    }

    /// A pool below its activation carries no `finalState` (zebrad sends
    /// empty `commitments`, zcashd a `finalRoot` alone): absent, never an
    /// empty tree, in the roots and in the treestate alike.
    #[test]
    fn a_pool_without_final_state_is_absent() {
        let below = json!({
            "hash": TREESTATE_HASH,
            "height": 1,
            "time": 1,
            "sapling": { "commitments": { "finalRoot": "ab".repeat(32) } },
            "orchard": { "commitments": {} },
        });

        let roots = complete_tree_roots(bare_block(), &below).expect("parses");
        assert_eq!(
            (roots.sapling, roots.orchard, roots.ironwood),
            (None, None, None)
        );
        let treestate = parse_treestate(&below).expect("parses");
        assert_eq!(
            (treestate.sapling, treestate.orchard, treestate.ironwood),
            (None, None, None)
        );
    }

    /// The block reply's roots are taken as written by Zebra: Sapling reversed
    /// back to natural order, Orchard natural already, sizes from `trees`.
    /// Those pools are then not hashed from the treestate, Ironwood is.
    #[test]
    fn block_reply_roots_replace_the_hashed_sapling_and_orchard_roots() {
        let block = json!({
            "hash": TREESTATE_HASH,
            "finalsaplingroot": format!("{}{}", "00".repeat(31), "ab"),
            "finalorchardroot": format!("{}{}", "cd", "00".repeat(31)),
            "trees": { "sapling": { "size": 7 }, "orchard": { "size": 9 } },
        });
        let block = parse_block_tree_roots(&block).expect("parses");
        let sapling = block.sapling.clone().expect("sapling from the block");
        assert_eq!(
            <[u8; 32]>::from(sapling.root)[0],
            0xab,
            "sapling is reversed back"
        );
        assert_eq!(u64::from(sapling.size), 7);
        let orchard = block.orchard.clone().expect("orchard from the block");
        assert_eq!(
            <[u8; 32]>::from(orchard.root)[0],
            0xcd,
            "orchard is natural already"
        );
        assert_eq!(u64::from(orchard.size), 9);

        // A treestate whose Sapling and Orchard trees are empty would hash to
        // the empty roots; the block's roots win, and only Ironwood is hashed.
        let treestate = json!({
            "hash": TREESTATE_HASH,
            "sapling": { "commitments": { "finalState": "" } },
            "orchard": { "commitments": { "finalState": "" } },
            "ironwood": { "commitments": { "finalState": "" } },
        });
        let roots = complete_tree_roots(block, &treestate).expect("completes");
        assert_eq!(roots.sapling.expect("sapling").root, sapling.root);
        assert_eq!(roots.orchard.expect("orchard").root, orchard.root);
        assert_eq!(
            roots
                .ironwood
                .expect("ironwood hashed from the treestate")
                .size,
            TreeSize::ZERO
        );
    }

    /// A block reply missing a root or a size leaves that pool to the treestate.
    #[test]
    fn a_pool_the_block_reply_lacks_is_hashed_from_the_treestate() {
        let block = json!({
            "hash": TREESTATE_HASH,
            "finalsaplingroot": "00".repeat(32),
            "trees": { "orchard": { "size": 1 } },
        });
        let block = parse_block_tree_roots(&block).expect("parses");
        assert!(
            block.sapling.is_none(),
            "a root without a size is not enough"
        );
        assert!(
            block.orchard.is_none(),
            "a size without a root is not enough"
        );
    }

    /// The two replies must describe the same block; a reorg between them is
    /// reported, not merged.
    #[test]
    fn a_treestate_for_another_block_is_refused() {
        let other = json!({ "hash": "00".repeat(32) });
        assert!(complete_tree_roots(bare_block(), &other).is_err());
    }

    /// Every pool the validator reports must reach the domain, keyed by its own
    /// `id`. The list is positional on the wire, so a dropped or misordered
    /// entry silently attributes value to the wrong pool.
    #[test]
    fn every_reported_value_pool_reaches_the_domain() {
        let info = parse_blockchain_info(&serde_json::json!({
            "chain": "regtest",
            "blocks": 100,
            "headers": 100,
            "estimatedheight": 100,
            "bestblockhash": "00".repeat(32),
            "difficulty": 1.0,
            "verificationprogress": 1.0,
            "chainwork": "00",
            "pruned": false,
            "size_on_disk": 0u64,
            "commitments": 0u64,
            "chainSupply": { "chainValueZat": 1_000u64, "monitored": true },
            "valuePools": [
                { "id": "transparent", "chainValueZat": 1u64, "monitored": true },
                { "id": "sprout", "chainValueZat": 2u64, "monitored": true },
                { "id": "sapling", "chainValueZat": 3u64, "monitored": true },
                { "id": "orchard", "chainValueZat": 4u64, "monitored": true },
                { "id": "ironwood", "chainValueZat": 5u64, "monitored": true },
            ],
            "nsmValueBalance": { "id": "nsm", "chainValueZat": 6u64, "monitored": true },
            "nsmValueBalanceZat": -7,
            "shieldedPoolFreezes": {
                "sapling": { "height": 4_000_000, "source": "configured" },
            },
            "consensus": { "chaintip": "00000000", "nextblock": "00000000" },
        }))
        .expect("a well-formed getblockchaininfo parses");

        assert_eq!(
            info.shielded_pool_freezes,
            Some(vec![ShieldedPoolFreeze {
                pool: "sapling".to_owned(),
                height: Height::try_from(4_000_000).expect("in range"),
                source: "configured".to_owned(),
            }])
        );
        let nsm = info.nsm_value_balance.as_ref().expect("the NSM entry");
        assert_eq!((nsm.id.as_str(), u64::from(nsm.chain_value)), ("nsm", 6));
        assert_eq!(info.nsm_value_balance_zat.map(i64::from), Some(-7));

        assert_eq!(
            info.value_pools
                .iter()
                .map(|pool| (pool.id.as_str(), u64::from(pool.chain_value)))
                .collect::<Vec<_>>(),
            vec![
                ("transparent", 1),
                ("sprout", 2),
                ("sapling", 3),
                ("orchard", 4),
                ("ironwood", 5),
            ]
        );
        assert_eq!(u64::from(info.chain_supply.chain_value), 1_000);
    }

    /// The three BIP70 chain names, and nothing else, name a network.
    #[test]
    fn chain_names_are_the_three_networks() {
        let network = |chain: &str| parse_network(&serde_json::json!({ "chain": chain }));
        assert!(matches!(network("main"), Ok(Network::Mainnet)));
        assert!(matches!(network("test"), Ok(Network::PubTestnet)));
        assert!(matches!(network("regtest"), Ok(Network::Regtest)));
        assert!(network("testnet").is_err());
        assert!(parse_network(&serde_json::json!({})).is_err());
    }

    /// The NU7 entry as zebrad 7 serves it on the public Testnet reaches the
    /// domain keyed by its branch id, and the tip branches read as NU7 past
    /// activation. Adoption keys on exactly these values.
    #[test]
    fn nu7_upgrade_entry_reaches_the_domain() {
        let info = parse_blockchain_info(&serde_json::json!({
            "chain": "test",
            "blocks": 4_465_027,
            "headers": 4_465_027,
            "estimatedheight": 4_465_027,
            "bestblockhash": "00".repeat(32),
            "difficulty": 1.0,
            "verificationprogress": 1.0,
            "chainwork": "00",
            "pruned": false,
            "size_on_disk": 0u64,
            "commitments": 0u64,
            "chainSupply": { "chainValueZat": 0u64, "monitored": true },
            "valuePools": [],
            "upgrades": {
                "37a5165b": { "name": "NU6.3", "activationheight": 4_134_000, "status": "active" },
                "77190ad9": { "name": "NU7", "activationheight": 4_465_026, "status": "active" },
            },
            "consensus": { "chaintip": "77190ad9", "nextblock": "77190ad9" },
        }))
        .expect("a zebrad 7 testnet getblockchaininfo parses");

        let nu7 = info
            .upgrades
            .iter()
            .find(|upgrade| u32::from(upgrade.branch_id) == 0x7719_0ad9)
            .expect("the NU7 entry is kept");
        assert_eq!(nu7.name, "NU7");
        assert_eq!(u32::from(nu7.activation_height), 4_465_026);
        assert_eq!(nu7.status, NetworkUpgradeStatus::Active);
        assert_eq!(u32::from(info.consensus.chain_tip), 0x7719_0ad9);
        assert_eq!(u32::from(info.consensus.next_block), 0x7719_0ad9);
    }

    /// The wire reports each pool balance twice — an exact `chainValueZat` and a
    /// ZEC `chainValue` float. A large mainnet balance has a `chainValue` that
    /// does not round-trip to a whole zatoshi: real sapling `529544.04149098`
    /// gives `529544.04149098 * 1e8 = 52954404149097.99`, off by a fraction of a
    /// zatoshi. The domain must read the exact integer and never the float.
    ///
    /// Regression gate for the mainnet-boot crash: `adopt_network` bypassed this
    /// parser and deserialized into zebra's `Zec`-typed response, whose
    /// `try_from = "f64"` rejected exactly this value with "floating point had
    /// fractional zatoshis". Reading `chainValueZat` here is what makes the
    /// domain immune, so if this ever flips to the float, boot breaks again.
    #[test]
    fn a_value_pool_reads_the_exact_zatoshi_over_a_lossy_zec_float() {
        // A real mainnet sapling balance, reported both ways. The ZEC float does
        // not round-trip: `SAPLING_ZEC * 1e8 = 52954404149097.99`, a fractional
        // zatoshi. Reading SAPLING_ZAT is what keeps the domain immune.
        const SAPLING_ZAT: u64 = 52_954_404_149_098;
        const SAPLING_ZEC: f64 = 529_544.04149098;

        let info = parse_blockchain_info(&serde_json::json!({
            "chain": "main",
            "blocks": 3_451_543,
            "headers": 3_451_543,
            "estimatedheight": 3_451_544,
            "bestblockhash": "00".repeat(32),
            "difficulty": 1.0,
            "verificationprogress": 1.0,
            "chainwork": "00",
            "pruned": false,
            "size_on_disk": 0u64,
            "commitments": 0u64,
            "chainSupply": { "chainValue": 16_882_668.9155448, "chainValueZat": 1_688_266_891_554_480u64, "monitored": true },
            "valuePools": [
                { "id": "sapling", "chainValue": SAPLING_ZEC, "chainValueZat": SAPLING_ZAT, "monitored": true },
            ],
            "consensus": { "chaintip": "00000000", "nextblock": "00000000" },
        }))
        .expect("a getblockchaininfo with lossy value-pool floats must still parse");

        let sapling = info
            .value_pools
            .iter()
            .find(|pool| pool.id == "sapling")
            .expect("sapling pool present");
        assert_eq!(
            u64::from(sapling.chain_value),
            SAPLING_ZAT,
            "must read the exact chainValueZat, not the lossy chainValue float"
        );
    }

    /// A validator that reports no pools at all is not an error: the field is
    /// optional, and an empty list says exactly that.
    #[test]
    fn absent_value_pools_parse_as_an_empty_list() {
        let info = parse_blockchain_info(&serde_json::json!({
            "chain": "regtest",
            "blocks": 0,
            "headers": 0,
            "estimatedheight": 0,
            "bestblockhash": "00".repeat(32),
            "difficulty": 1.0,
            "verificationprogress": 1.0,
            "chainwork": "00",
            "pruned": false,
            "size_on_disk": 0u64,
            "commitments": 0u64,
            "chainSupply": { "chainValueZat": 0u64, "monitored": true },
            "consensus": { "chaintip": "00000000", "nextblock": "00000000" },
        }))
        .expect("a getblockchaininfo without pools parses");

        assert!(info.value_pools.is_empty());
        assert_eq!(info.nsm_value_balance, None);
    }

    /// The whole verbose entry, in the fields and units Zakura `d38a60ec1`
    /// answered with for a PQ funding on a regtest (zebrad's): fees in ZEC
    /// but `descendantfees` in zatoshis. The dependent entry is built here.
    #[test]
    fn verbose_mempool_is_read_whole() {
        let parent = "e70a3e3234fc55f1956fc5ea4f3f26905b9bf2c3d8077f4a814fbfaa5824f03b";
        let value = json!({
            parent: {
                "depends": [], "descendantcount": 2, "descendantfees": 280_000,
                "descendantsize": 8_090, "fee": 0.0001, "height": 107,
                "modifiedfee": 0.0001, "size": 172, "time": 1_796_894_035i64,
            },
            ASYMMETRIC_HEX: {
                "depends": [parent], "descendantcount": 1, "descendantfees": 270_000,
                "descendantsize": 7_918, "fee": 0.0027, "height": 107,
                "modifiedfee": 0.0027, "size": 7_918, "time": 1_796_894_036i64,
            },
        });
        let entries = parse_mempool_verbose(&value).expect("parses");
        let funding = entries
            .iter()
            .find(|entry| entry.txid.to_string() == parent)
            .expect("listed");
        assert_eq!(
            (
                funding.size,
                u64::from(funding.fee),
                u64::from(funding.modified_fee)
            ),
            (172, 10_000, 10_000)
        );
        assert_eq!(
            (funding.time, u32::from(funding.height)),
            (1_796_894_035, 107)
        );
        assert_eq!(
            (funding.descendant_count, funding.descendant_size),
            (2, 8_090)
        );
        assert_eq!(u64::from(funding.descendant_fees), 280_000);
        assert!(funding.depends.is_empty());
        let spend = entries.iter().find(|entry| entry.txid != funding.txid);
        assert_eq!(spend.expect("listed").depends, vec![funding.txid]);

        // a missing field is an error, never a default
        let mut short = value;
        short[parent]
            .as_object_mut()
            .expect("an entry")
            .remove("fee");
        assert!(parse_mempool_verbose(&short).is_err());
    }

    /// The verbose listing carries far more per entry than Zaino reads. Only
    /// `height` and `time` are taken, and an entry missing `time` is still a
    /// usable answer — the entry height is the field Zaino acts on.
    #[test]
    fn verbose_mempool_takes_only_the_entry_height_and_time() {
        let value = json!({
            ASYMMETRIC_HEX: {
                "size": 1_234,
                "fee": 1_000,
                "time": 1_700_000_000i64,
                "height": 2_500_000,
                "descendantcount": 1,
                "depends": [],
            },
        });

        let entries = parse_mempool_metadata(&value).expect("verbose mempool parses");

        assert_eq!(entries.len(), 1);
        assert_eq!(u32::from(entries[0].entry_height), 2_500_000);
        assert_eq!(entries[0].entry_time, Some(1_700_000_000));
        assert_eq!(
            <[u8; 32]>::from(entries[0].txid),
            reversed_bytes(),
            "txids are reversed on the wire, keys included"
        );
    }

    /// An entry without `time` parses; one without `height` does not. The
    /// timestamp is informational, but the entry height is a protocol field
    /// Zaino stamps onto its mempool entries — inventing one would put a wrong
    /// consensus branch id on a served transaction.
    #[test]
    fn a_verbose_entry_needs_its_height_but_not_its_time() {
        let without_time = json!({ ASYMMETRIC_HEX: { "height": 2_500_000 } });
        let entries = parse_mempool_metadata(&without_time).expect("height alone parses");
        assert_eq!(entries[0].entry_time, None);

        let without_height = json!({ ASYMMETRIC_HEX: { "time": 1_700_000_000i64 } });
        assert!(matches!(
            parse_mempool_metadata(&without_height),
            Err(ParseError::MissingField("height"))
        ));
    }

    /// The cap is checked on the declared entry count, before any entry is
    /// decoded — that is what bounds the parse's peak allocation and, upstream,
    /// stops a pathological listing from driving a million raw-transaction
    /// fetches. At the cap is accepted; one over is refused.
    #[test]
    fn an_oversized_mempool_listing_is_refused_on_its_count() {
        assert!(enforce_listing_cap("txid", MAX_MEMPOOL_LISTING_ENTRIES).is_ok());

        for kind in ["txid", "verbose"] {
            assert!(
                matches!(
                    enforce_listing_cap(kind, MAX_MEMPOOL_LISTING_ENTRIES + 1),
                    Err(ParseError::ListingTooLarge { .. })
                ),
                "the {kind} listing must be capped"
            );
        }
    }

    /// `getrawtransaction` at verbosity 0 answers with a bare hex string, not
    /// an object — a different shape from the verbosity-1 response
    /// [`parse_transaction_verbose`] reads.
    #[test]
    fn a_raw_transaction_is_a_bare_hex_string() {
        assert_eq!(
            parse_raw_transaction(&json!("deadbeef")).expect("hex parses"),
            vec![0xde, 0xad, 0xbe, 0xef]
        );
        assert!(matches!(
            parse_raw_transaction(&json!({ "hex": "deadbeef" })),
            Err(ParseError::UnexpectedType { .. })
        ));
    }
}
