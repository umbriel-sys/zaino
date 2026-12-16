//! One network-upgrade schedule: the blocks' transaction formats and branch
//! ids, which pools are active, and what `getblockchaininfo` reports.

use zaino_consensus::branch_id;
use zaino_primitives::types::{
    ActivationHeights, ConsensusBranchId, Height, NetworkUpgradeInfo, NetworkUpgradeStatus,
    ShieldedPool,
};

/// A network upgrade the builder schedules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Upgrade {
    /// Overwinter: v3 transactions.
    Overwinter,
    /// Sapling: v4 transactions, the Sapling pool.
    Sapling,
    /// Blossom.
    Blossom,
    /// Heartwood.
    Heartwood,
    /// Canopy.
    Canopy,
    /// NU5: v5 transactions, the Orchard pool.
    Nu5,
    /// NU6.
    Nu6,
    /// NU6.1.
    Nu6_1,
    /// NU6.2.
    Nu6_2,
    /// NU6.3: v6 transactions, the Ironwood pool.
    Nu6_3,
    /// NU7.
    Nu7,
    /// NU8.
    Nu8,
}

impl Upgrade {
    /// Every upgrade, in activation order.
    pub const ALL: [Self; 12] = [
        Self::Overwinter,
        Self::Sapling,
        Self::Blossom,
        Self::Heartwood,
        Self::Canopy,
        Self::Nu5,
        Self::Nu6,
        Self::Nu6_1,
        Self::Nu6_2,
        Self::Nu6_3,
        Self::Nu7,
        Self::Nu8,
    ];

    /// Its consensus branch id.
    pub fn branch_id(self) -> u32 {
        match self {
            Self::Overwinter => branch_id::OVERWINTER,
            Self::Sapling => branch_id::SAPLING,
            Self::Blossom => branch_id::BLOSSOM,
            Self::Heartwood => branch_id::HEARTWOOD,
            Self::Canopy => branch_id::CANOPY,
            Self::Nu5 => branch_id::NU5,
            Self::Nu6 => branch_id::NU6,
            Self::Nu6_1 => branch_id::NU6_1,
            Self::Nu6_2 => branch_id::NU6_2,
            Self::Nu6_3 => branch_id::NU6_3,
            Self::Nu7 => branch_id::NU7,
            Self::Nu8 => branch_id::NU8,
        }
    }

    /// Its name as zcashd reports it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Overwinter => "Overwinter",
            Self::Sapling => "Sapling",
            Self::Blossom => "Blossom",
            Self::Heartwood => "Heartwood",
            Self::Canopy => "Canopy",
            Self::Nu5 => "NU5",
            Self::Nu6 => "NU6",
            Self::Nu6_1 => "NU6.1",
            Self::Nu6_2 => "NU6.2",
            Self::Nu6_3 => "NU6.3",
            Self::Nu7 => "NU7",
            Self::Nu8 => "NU8",
        }
    }

    /// The upgrade a pool activates with.
    pub fn of_pool(pool: ShieldedPool) -> Self {
        match pool {
            ShieldedPool::Sapling => Self::Sapling,
            ShieldedPool::Orchard => Self::Nu5,
            ShieldedPool::Ironwood => Self::Nu6_3,
        }
    }
}

/// The shares of each block subsidy a network's funding streams deposit
/// into the lockboxes, in hundredths: a regtest node configured with a
/// deferred stream from its NU6 height and an FDLDF stream from its NU8
/// height.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LockboxStreams {
    /// The deferred development fund lockbox's share, from NU6 (ZIP 1015).
    pub deferred: u64,
    /// The FDLDF lockbox's share, from NU8 (ZIP 1018).
    pub fdldf: u64,
}

impl Default for LockboxStreams {
    /// ZIP 1015's deferred share and no FDLDF stream.
    fn default() -> Self {
        Self {
            deferred: 12,
            fdldf: 0,
        }
    }
}

/// What the NU6.1 activation block disburses from the deferred lockbox
/// (ZIP 271), in zatoshis: Zakura requires a disbursement on every network.
pub const LOCKBOX_DISBURSEMENT: u64 = 1;
/// The P2SH address the disbursement pays.
pub const LOCKBOX_DISBURSEMENT_ADDRESS: &str = "t2RnBRiqrN1nW4ecZs1Fj3WWjNdnSs4kiX8";

/// A schedule no validator runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScheduleError {
    /// An upgrade is scheduled without one before it.
    Skips {
        /// The upgrade scheduled.
        scheduled: Upgrade,
        /// The earlier upgrade missing.
        missing: Upgrade,
    },
    /// An upgrade activates below one before it.
    Order {
        /// The earlier upgrade.
        earlier: Upgrade,
        /// The later upgrade, scheduled below it.
        later: Upgrade,
    },
    /// NU6.1 activates without a deferred lockbox funded from an earlier
    /// NU6: its activation block could not disburse.
    UnfundedLockbox,
    /// The lockbox streams take more than the whole subsidy.
    Streams(LockboxStreams),
}

impl core::fmt::Display for ScheduleError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Skips { scheduled, missing } => write!(
                f,
                "{} is scheduled without {}",
                scheduled.name(),
                missing.name()
            ),
            Self::Order { earlier, later } => {
                write!(f, "{} activates below {}", later.name(), earlier.name())
            }
            Self::UnfundedLockbox => write!(
                f,
                "NU6.1 needs NU6 at a lower height and a deferred lockbox stream"
            ),
            Self::Streams(streams) => write!(
                f,
                "lockbox streams of {} and {} hundredths exceed the subsidy",
                streams.deferred, streams.fdldf
            ),
        }
    }
}

/// A network's consensus schedule: its upgrade activation heights and its
/// lockbox funding streams.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Activations {
    heights: Vec<(Upgrade, u32)>,
    streams: LockboxStreams,
}

impl Default for Activations {
    /// [`Activations::through`] NU6.2 from height 1, as a regtest node
    /// runs: genesis is pre-Overwinter; Sapling and Orchard active, no
    /// Ironwood.
    fn default() -> Self {
        Self::through(Upgrade::Nu6_2, 1)
    }
}

impl Activations {
    /// No upgrade: every block pre-Overwinter.
    pub fn none() -> Self {
        Self {
            heights: Vec::new(),
            streams: LockboxStreams::default(),
        }
    }

    /// The same schedule with `streams`.
    pub fn with_lockbox_streams(self, streams: LockboxStreams) -> Self {
        Self { streams, ..self }
    }

    /// The height `upgrade` itself activates at.
    pub fn activation(&self, upgrade: Upgrade) -> Option<u32> {
        let scheduled = self.heights.iter().find(|(at, _)| *at == upgrade);
        scheduled.map(|(_, height)| *height)
    }

    /// Whether zebrad and Zakura would both run the schedule: every upgrade
    /// below the last scheduled one is scheduled, none below one before it,
    /// and NU6.1 follows an NU6 that funds the deferred lockbox, so its
    /// activation block can disburse [`LOCKBOX_DISBURSEMENT`].
    pub fn validate(&self) -> Result<(), ScheduleError> {
        let mut earlier: Option<(Upgrade, Option<u32>)> = None;
        for upgrade in Upgrade::ALL {
            let at = self.activation(upgrade);
            match (earlier, at) {
                (Some((missing, None)), Some(_)) => {
                    return Err(ScheduleError::Skips {
                        scheduled: upgrade,
                        missing,
                    })
                }
                (Some((before, Some(below))), Some(at)) if at < below => {
                    return Err(ScheduleError::Order {
                        earlier: before,
                        later: upgrade,
                    })
                }
                _ => {}
            }
            earlier = Some((upgrade, at));
        }
        let streams = self.streams;
        let shares = streams.deferred.checked_add(streams.fdldf);
        if shares.is_none_or(|shares| shares > 100) {
            return Err(ScheduleError::Streams(streams));
        }
        let funded = |nu6_1: u32| {
            streams.deferred > 0 && self.activation(Upgrade::Nu6).is_some_and(|nu6| nu6 < nu6_1)
        };
        match self.activation(Upgrade::Nu6_1) {
            Some(nu6_1) if !funded(nu6_1) => Err(ScheduleError::UnfundedLockbox),
            _ => Ok(()),
        }
    }

    /// The lockbox funding streams.
    pub fn lockbox_streams(&self) -> LockboxStreams {
        self.streams
    }

    /// The first height at which `upgrade` or a later one is in force.
    pub fn since(&self, upgrade: Upgrade) -> Option<u32> {
        self.heights
            .iter()
            .filter(|(scheduled, _)| *scheduled >= upgrade)
            .map(|(_, height)| *height)
            .min()
    }

    /// Whether `upgrade` or a later one is in force at `height`.
    pub fn from(&self, upgrade: Upgrade, height: u32) -> bool {
        self.in_force(height).is_some_and(|now| now >= upgrade)
    }

    /// Every upgrade up to and including `last`: through NU6 at `height`,
    /// and from NU6.1 at the height above it, once NU6 has funded the
    /// lockbox NU6.1's activation block disburses from.
    pub fn through(last: Upgrade, height: u32) -> Self {
        let at = |upgrade: Upgrade| match upgrade >= Upgrade::Nu6_1 {
            true => height.saturating_add(1),
            false => height,
        };
        Self {
            heights: Upgrade::ALL
                .into_iter()
                .filter(|upgrade| *upgrade <= last)
                .map(|upgrade| (upgrade, at(upgrade)))
                .collect(),
            streams: LockboxStreams::default(),
        }
    }

    /// The same schedule with `upgrade` at `height`.
    pub fn at(mut self, upgrade: Upgrade, height: u32) -> Self {
        self.heights.retain(|(scheduled, _)| *scheduled != upgrade);
        self.heights.push((upgrade, height));
        self.heights.sort();
        self
    }

    /// The upgrade in force at `height` (`None` = pre-Overwinter): the latest
    /// activated at or below it.
    pub fn in_force(&self, height: u32) -> Option<Upgrade> {
        self.heights
            .iter()
            .filter(|(_, from)| *from <= height)
            .map(|(upgrade, _)| *upgrade)
            .max()
    }

    /// Whether `pool` is active at `height`.
    pub fn active(&self, pool: ShieldedPool, height: u32) -> bool {
        self.in_force(height)
            .is_some_and(|upgrade| upgrade >= Upgrade::of_pool(pool))
    }

    /// The schedule as a regtest node is configured with it.
    pub fn activation_heights(&self) -> ActivationHeights {
        let at = |upgrade: Upgrade| {
            self.heights
                .iter()
                .find(|(scheduled, _)| *scheduled == upgrade)
                .map(|(_, height)| *height)
        };
        ActivationHeights {
            before_overwinter: Some(1),
            overwinter: at(Upgrade::Overwinter),
            sapling: at(Upgrade::Sapling),
            blossom: at(Upgrade::Blossom),
            heartwood: at(Upgrade::Heartwood),
            canopy: at(Upgrade::Canopy),
            nu5: at(Upgrade::Nu5),
            nu6: at(Upgrade::Nu6),
            nu6_1: at(Upgrade::Nu6_1),
            nu6_2: at(Upgrade::Nu6_2),
            nu6_3: at(Upgrade::Nu6_3),
            nu7: at(Upgrade::Nu7),
            nu8: at(Upgrade::Nu8),
        }
    }

    /// The schedule a validator reported, with no lockbox streams.
    pub(crate) fn of_upgrades(upgrades: &[NetworkUpgradeInfo]) -> Self {
        Self {
            streams: LockboxStreams::default(),
            heights: Upgrade::ALL
                .into_iter()
                .filter_map(|upgrade| {
                    upgrades
                        .iter()
                        .find(|info| info.name == upgrade.name())
                        .map(|info| (upgrade, u32::from(info.activation_height)))
                })
                .collect(),
        }
    }

    /// The schedule as a validator reports it (status set against the tip
    /// when answered).
    pub fn upgrades(&self) -> Vec<NetworkUpgradeInfo> {
        self.heights
            .iter()
            .filter_map(|(upgrade, height)| {
                Some(NetworkUpgradeInfo {
                    branch_id: ConsensusBranchId::new(upgrade.branch_id()),
                    name: upgrade.name().to_owned(),
                    activation_height: Height::try_from(*height).ok()?,
                    status: NetworkUpgradeStatus::Pending,
                })
            })
            .collect()
    }
}
