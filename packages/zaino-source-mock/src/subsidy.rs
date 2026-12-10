//! Block subsidies and coinbase claims, as zebrad and Zakura compute them
//! for a Regtest network (protocol §7.8, ZIP 218, ZIP 235, ZIP 1018).
//!
//! No slow start, a 144-block pre-Blossom halving interval, the Testnet
//! founders' addresses, and no funding streams but the schedule's lockbox
//! streams. From NU6 a coinbase claims exactly the subsidy and the miner's
//! share of the fees; the builder claims as much before it. NU6.1's
//! activation block disburses from the deferred lockbox (ZIP 271), which
//! Zakura requires of every network.
//!
//! NSM reissuance (ZIP 234) is not modelled: it starts after the third
//! halving of a schedule with NU7, and a subsidy from there is refused.

use zaino_primitives::types::TransparentAddress;

use crate::schedule::{Activations, Upgrade, LOCKBOX_DISBURSEMENT, LOCKBOX_DISBURSEMENT_ADDRESS};
use crate::v7::{DEFERRED_LOCKBOX, FDLDF_LOCKBOX};

/// The subsidy before the first halving at the pre-Blossom spacing.
const MAX_BLOCK_SUBSIDY: u64 = 1_250_000_000;
/// Regtest's pre-Blossom halving interval.
const PRE_BLOSSOM_HALVING_INTERVAL: u64 = 144;
const PRE_BLOSSOM_SPACING: u64 = 150;
const POST_BLOSSOM_SPACING: u64 = 75;
const POST_NU7_SPACING: u64 = 25;
/// A funding stream's share is in hundredths.
const STREAM_DENOMINATOR: u64 = 100;
/// The halving after which a schedule with NU7 reissues.
const REISSUANCE_HALVING: u32 = 3;

/// Why the mock states no subsidy or claim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubsidyError {
    /// The height is past the third halving of a schedule with NU7, where
    /// the subsidy depends on the NSM balance.
    Reissuance {
        /// The height asked.
        height: u32,
    },
    /// No founders' address is defined for the height.
    FoundersAddress {
        /// The height asked.
        height: u32,
    },
    /// An address the mock pays does not decode.
    Address(&'static str),
    /// An amount is out of range.
    Amount,
}

impl core::fmt::Display for SubsidyError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Reissuance { height } => write!(
                f,
                "height {height} is past the third halving with NU7: NSM reissuance is not modelled"
            ),
            Self::FoundersAddress { height } => {
                write!(f, "no founders' address for height {height}")
            }
            Self::Address(address) => write!(f, "{address} is no transparent address"),
            Self::Amount => write!(f, "amount out of range"),
        }
    }
}

/// The target spacing at `height`, in seconds.
fn spacing(activations: &Activations, height: u32) -> u64 {
    if activations.from(Upgrade::Nu7, height) {
        POST_NU7_SPACING
    } else if activations.from(Upgrade::Blossom, height) {
        POST_BLOSSOM_SPACING
    } else {
        PRE_BLOSSOM_SPACING
    }
}

/// `Halving(height)`: the block seconds scheduled below `height` over the
/// pre-Blossom halving interval's.
pub(crate) fn halving(activations: &Activations, height: u32) -> Result<u32, SubsidyError> {
    let eras = [
        (Some(0), PRE_BLOSSOM_SPACING),
        (activations.since(Upgrade::Blossom), POST_BLOSSOM_SPACING),
        (activations.since(Upgrade::Nu7), POST_NU7_SPACING),
    ];
    let starts: Vec<(u32, u64)> = eras
        .into_iter()
        .filter_map(|(start, spacing)| Some((start.filter(|start| *start <= height)?, spacing)))
        .collect();
    let ends = starts
        .iter()
        .skip(1)
        .map(|(start, _)| *start)
        .chain([height]);
    let seconds = starts
        .iter()
        .zip(ends)
        .try_fold(0u64, |total, ((start, spacing), end)| {
            let blocks = u64::from(end.checked_sub(*start)?);
            total.checked_add(blocks.checked_mul(*spacing)?)
        })
        .ok_or(SubsidyError::Amount)?;
    u32::try_from(seconds / (PRE_BLOSSOM_HALVING_INTERVAL * PRE_BLOSSOM_SPACING))
        .map_err(|_| SubsidyError::Amount)
}

/// `BlockSubsidy(height)`.
pub(crate) fn block_subsidy(activations: &Activations, height: u32) -> Result<u64, SubsidyError> {
    let halving = halving(activations, height)?;
    if activations.since(Upgrade::Nu7).is_some() && halving >= REISSUANCE_HALVING {
        return Err(SubsidyError::Reissuance { height });
    }
    let at_spacing = MAX_BLOCK_SUBSIDY * spacing(activations, height) / PRE_BLOSSOM_SPACING;
    // past 63 halvings nothing is issued
    Ok(at_spacing.checked_shr(halving).unwrap_or(0))
}

/// `NSMFeeContribution(height)`: the part of a block's `fees` removed from
/// circulation, six tenths from NU7.
pub(crate) fn nsm_fee_contribution(activations: &Activations, height: u32, fees: u64) -> u64 {
    match activations.from(Upgrade::Nu7, height) {
        // the exact floor, without overflowing `fees * 6`
        true => fees / 10 * 6 + fees % 10 * 6 / 10,
        false => 0,
    }
}

/// `FoundersReward(height)`: a fifth of the subsidy before the first
/// halving and before Canopy.
fn founders_reward(activations: &Activations, height: u32) -> Result<u64, SubsidyError> {
    let ended = activations.from(Upgrade::Canopy, height) || halving(activations, height)? >= 1;
    match ended {
        true => Ok(0),
        false => Ok(block_subsidy(activations, height)? / 5),
    }
}

/// The P2SH script the founders' reward at `height` pays.
fn founders_script(activations: &Activations, height: u32) -> Result<Vec<u8>, SubsidyError> {
    /// Heights each address is paid for: the first halving's over the list.
    const ADDRESS_INTERVAL: u32 = 3;
    let adjusted = match activations
        .since(Upgrade::Blossom)
        .filter(|blossom| *blossom <= height)
    {
        Some(blossom) => blossom + (height - blossom) / 2,
        None => height,
    };
    let address = usize::try_from(adjusted / ADDRESS_INTERVAL)
        .ok()
        .and_then(|index| FOUNDER_ADDRESSES.get(index))
        .ok_or(SubsidyError::FoundersAddress { height })?;
    p2sh(address)
}

/// The standard script paying the P2SH `address`.
fn p2sh(address: &'static str) -> Result<Vec<u8>, SubsidyError> {
    let key = TransparentAddress::try_new(address)
        .map_err(|_| SubsidyError::Address(address))?
        .key();
    let mut script = vec![0xa9, 0x14];
    script.extend(key.hash);
    script.push(0x87);
    Ok(script)
}

/// What the block at a height issues and what its coinbase may claim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Issuance {
    /// The block subsidy.
    pub(crate) subsidy: u64,
    /// The founders' reward, part of the subsidy.
    pub(crate) founders: u64,
    /// The deferred lockbox's deposit, part of the subsidy.
    pub(crate) deferred: u64,
    /// The FDLDF lockbox's deposit, part of the subsidy.
    pub(crate) fdldf: u64,
    /// What the block disburses from the deferred lockbox: NU6.1's
    /// activation block only.
    pub(crate) disbursement: u64,
    /// The fees the block's other transactions pay.
    pub(crate) fees: u64,
    /// The part of `fees` removed from circulation.
    pub(crate) nsm_contribution: u64,
}

impl Issuance {
    /// The issuance at `height` of a block whose other transactions pay
    /// `fees`.
    pub(crate) fn at(
        activations: &Activations,
        height: u32,
        fees: u64,
    ) -> Result<Self, SubsidyError> {
        let subsidy = block_subsidy(activations, height)?;
        let streams = activations.lockbox_streams();
        let share = |hundredths: u64, since: Upgrade| match activations.from(since, height) {
            true => u128::from(subsidy)
                .checked_mul(u128::from(hundredths))
                .and_then(|value| u64::try_from(value / u128::from(STREAM_DENOMINATOR)).ok())
                .ok_or(SubsidyError::Amount),
            false => Ok(0),
        };
        let activates_nu6_1 = activations.activation(Upgrade::Nu6_1) == Some(height);
        Ok(Self {
            subsidy,
            founders: founders_reward(activations, height)?,
            deferred: share(streams.deferred, Upgrade::Nu6)?,
            fdldf: share(streams.fdldf, Upgrade::Nu8)?,
            disbursement: match activates_nu6_1 {
                true => LOCKBOX_DISBURSEMENT,
                false => 0,
            },
            fees,
            nsm_contribution: nsm_fee_contribution(activations, height, fees),
        })
    }

    /// The lockbox disbursement output of the NU6.1 activation block's
    /// coinbase: paid from the deferred lockbox, not the subsidy.
    pub(crate) fn disbursement_output(&self) -> Result<Option<(u64, Vec<u8>)>, SubsidyError> {
        match self.disbursement {
            0 => Ok(None),
            value => Ok(Some((value, p2sh(LOCKBOX_DISBURSEMENT_ADDRESS)?))),
        }
    }

    /// The lockbox deposits a v7 coinbase states: ascending, none zero.
    pub(crate) fn lockbox_deposits(&self) -> Vec<(u32, u64)> {
        [
            (DEFERRED_LOCKBOX, self.deferred),
            (FDLDF_LOCKBOX, self.fdldf),
        ]
        .into_iter()
        .filter(|(_, value)| *value > 0)
        .collect()
    }

    /// `MinerSubsidy(height)`: the subsidy less the founders' reward and
    /// the funding streams.
    pub(crate) fn miner_subsidy(&self) -> Result<u64, SubsidyError> {
        self.subsidy
            .checked_sub(self.founders)
            .and_then(|left| left.checked_sub(self.deferred))
            .and_then(|left| left.checked_sub(self.fdldf))
            .ok_or(SubsidyError::Amount)
    }

    /// What the miner's outputs pay: the miner subsidy and the fees left
    /// after the NSM contribution.
    pub(crate) fn miner_claim(&self) -> Result<u64, SubsidyError> {
        self.fees
            .checked_sub(self.nsm_contribution)
            .and_then(|fees| self.miner_subsidy().ok()?.checked_add(fees))
            .ok_or(SubsidyError::Amount)
    }

    /// The founders' reward output of the coinbase at `height`, where
    /// consensus requires one.
    pub(crate) fn founders_output(
        &self,
        activations: &Activations,
        height: u32,
    ) -> Result<Option<(u64, Vec<u8>)>, SubsidyError> {
        match (height, self.founders) {
            (0, _) | (_, 0) => Ok(None),
            (_, value) => Ok(Some((value, founders_script(activations, height)?))),
        }
    }
}

/// The Testnet founders' reward addresses, which Regtest shares.
const FOUNDER_ADDRESSES: [&str; 48] = [
    "t2UNzUUx8mWBCRYPRezvA363EYXyEpHokyi",
    "t2N9PH9Wk9xjqYg9iin1Ua3aekJqfAtE543",
    "t2NGQjYMQhFndDHguvUw4wZdNdsssA6K7x2",
    "t2ENg7hHVqqs9JwU5cgjvSbxnT2a9USNfhy",
    "t2BkYdVCHzvTJJUTx4yZB8qeegD8QsPx8bo",
    "t2J8q1xH1EuigJ52MfExyyjYtN3VgvshKDf",
    "t2Crq9mydTm37kZokC68HzT6yez3t2FBnFj",
    "t2EaMPUiQ1kthqcP5UEkF42CAFKJqXCkXC9",
    "t2F9dtQc63JDDyrhnfpzvVYTJcr57MkqA12",
    "t2LPirmnfYSZc481GgZBa6xUGcoovfytBnC",
    "t26xfxoSw2UV9Pe5o3C8V4YybQD4SESfxtp",
    "t2D3k4fNdErd66YxtvXEdft9xuLoKD7CcVo",
    "t2DWYBkxKNivdmsMiivNJzutaQGqmoRjRnL",
    "t2C3kFF9iQRxfc4B9zgbWo4dQLLqzqjpuGQ",
    "t2MnT5tzu9HSKcppRyUNwoTp8MUueuSGNaB",
    "t2AREsWdoW1F8EQYsScsjkgqobmgrkKeUkK",
    "t2Vf4wKcJ3ZFtLj4jezUUKkwYR92BLHn5UT",
    "t2K3fdViH6R5tRuXLphKyoYXyZhyWGghDNY",
    "t2VEn3KiKyHSGyzd3nDw6ESWtaCQHwuv9WC",
    "t2F8XouqdNMq6zzEvxQXHV1TjwZRHwRg8gC",
    "t2BS7Mrbaef3fA4xrmkvDisFVXVrRBnZ6Qj",
    "t2FuSwoLCdBVPwdZuYoHrEzxAb9qy4qjbnL",
    "t2SX3U8NtrT6gz5Db1AtQCSGjrpptr8JC6h",
    "t2V51gZNSoJ5kRL74bf9YTtbZuv8Fcqx2FH",
    "t2FyTsLjjdm4jeVwir4xzj7FAkUidbr1b4R",
    "t2EYbGLekmpqHyn8UBF6kqpahrYm7D6N1Le",
    "t2NQTrStZHtJECNFT3dUBLYA9AErxPCmkka",
    "t2GSWZZJzoesYxfPTWXkFn5UaxjiYxGBU2a",
    "t2RpffkzyLRevGM3w9aWdqMX6bd8uuAK3vn",
    "t2JzjoQqnuXtTGSN7k7yk5keURBGvYofh1d",
    "t2AEefc72ieTnsXKmgK2bZNckiwvZe3oPNL",
    "t2NNs3ZGZFsNj2wvmVd8BSwSfvETgiLrD8J",
    "t2ECCQPVcxUCSSQopdNquguEPE14HsVfcUn",
    "t2JabDUkG8TaqVKYfqDJ3rqkVdHKp6hwXvG",
    "t2FGzW5Zdc8Cy98ZKmRygsVGi6oKcmYir9n",
    "t2DUD8a21FtEFn42oVLp5NGbogY13uyjy9t",
    "t2UjVSd3zheHPgAkuX8WQW2CiC9xHQ8EvWp",
    "t2TBUAhELyHUn8i6SXYsXz5Lmy7kDzA1uT5",
    "t2Tz3uCyhP6eizUWDc3bGH7XUC9GQsEyQNc",
    "t2NysJSZtLwMLWEJ6MH3BsxRh6h27mNcsSy",
    "t2KXJVVyyrjVxxSeazbY9ksGyft4qsXUNm9",
    "t2J9YYtH31cveiLZzjaE4AcuwVho6qjTNzp",
    "t2QgvW4sP9zaGpPMH1GRzy7cpydmuRfB4AZ",
    "t2NDTJP9MosKpyFPHJmfjc5pGCvAU58XGa4",
    "t29pHDBWq7qN4EjwSEHg8wEqYe9pkmVrtRP",
    "t2Ez9KM8VJLuArcxuEkNRAkhNvidKkzXcjJ",
    "t2D5y7J5fpXajLbGrMBQkFg2mFN8fo3n8cX",
    "t2UV2wr1PTaUiybpkV3FdSdGxUJeZdZztyt",
];
