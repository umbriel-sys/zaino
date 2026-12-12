//! The mock's subsidies and coinbases against zebra-chain 19 (zebrad
//! 8.0.0-rc.1): its schedule functions, and its consensus checks run on the
//! builder's blocks through v6 (`v7_tests` covers v7 coinbases).

use std::collections::HashMap;

use zaino_primitives::types::Height;
use zaino_source::OneShotGetBlockSubsidy as _;
use zebra_chain::block::{Block, Height as ZebraHeight};
use zebra_chain::parameters::subsidy as zebra;
use zebra_chain::parameters::Network;
use zebra_chain::serialization::ZcashDeserialize as _;

use crate::builder::FEE;
use crate::subsidy::{self, Issuance};
use crate::{Activations, BlockSpec, ChainBuilder, MockBlock, NodeFacts, Upgrade};

fn zats(amount: zebra_chain::amount::Amount<zebra_chain::amount::NonNegative>) -> u64 {
    u64::try_from(i64::from(amount)).expect("non-negative")
}

fn amount(value: u64) -> zebra_chain::amount::Amount<zebra_chain::amount::NonNegative> {
    i64::try_from(value)
        .expect("small")
        .try_into()
        .expect("an amount")
}

/// zebra's Regtest on the schedule: its heights, a deferred stream from
/// NU6 and the NU6.1 disbursement.
fn network(activations: &Activations) -> Network {
    use zebra_chain::parameters::testnet::{
        ConfiguredFundingStreamRecipient, ConfiguredFundingStreams, ConfiguredLockboxDisbursement,
        RegtestParameters,
    };
    let stream = activations.activation(Upgrade::Nu6).map(|nu6| {
        let recipient = ConfiguredFundingStreamRecipient {
            receiver: zebra::FundingStreamReceiver::Deferred,
            numerator: activations.lockbox_streams().deferred,
            addresses: None,
        };
        ConfiguredFundingStreams {
            height_range: Some(ZebraHeight(nu6)..ZebraHeight(10_000_000)),
            recipients: Some(vec![recipient]),
        }
    });
    let disbursement = activations.activation(Upgrade::Nu6_1).map(|_| {
        vec![ConfiguredLockboxDisbursement {
            address: crate::LOCKBOX_DISBURSEMENT_ADDRESS.to_owned(),
            amount: amount(crate::LOCKBOX_DISBURSEMENT),
        }]
    });
    Network::new_regtest(RegtestParameters {
        activation_heights: activations.activation_heights().to_zebra(),
        funding_streams: stream.map(|stream| vec![stream]),
        lockbox_disbursements: disbursement,
        ..RegtestParameters::default()
    })
}

/// Founders' rewards to a height past Canopy: Blossom at 60, Canopy at 130.
fn early() -> Activations {
    Activations::none()
        .at(Upgrade::Overwinter, 1)
        .at(Upgrade::Sapling, 1)
        .at(Upgrade::Blossom, 60)
        .at(Upgrade::Heartwood, 130)
        .at(Upgrade::Canopy, 130)
        .at(Upgrade::Nu5, 140)
        .at(Upgrade::Nu6, 150)
}

fn schedules() -> Vec<Activations> {
    vec![
        Activations::default(),
        Activations::through(Upgrade::Nu6_3, 1),
        Activations::through(Upgrade::Nu7, 1),
        Activations::through(Upgrade::Nu6_3, 1).at(Upgrade::Nu7, 120),
        Activations::through(Upgrade::Nu6_3, 1)
            .at(Upgrade::Nu7, 40)
            .at(Upgrade::Nu8, 90),
        early(),
        early()
            .at(Upgrade::Nu6_1, 160)
            .at(Upgrade::Nu6_2, 400)
            .at(Upgrade::Nu6_3, 400)
            .at(Upgrade::Nu7, 900),
    ]
}

/// The halving index, the subsidy, the founders' reward and the fee
/// contribution are zebra's at every height, through every halving; zebra
/// never reissues on these schedules (ZIP 237 finds no crossing).
#[test]
fn the_schedule_is_zebras() {
    for activations in schedules() {
        let net = network(&activations);
        for height in (0..400)
            .chain((400..6_000).step_by(7))
            .chain((6_000..80_000).step_by(997))
        {
            let at = ZebraHeight(height);
            let context = format!("{activations:?} at {height}");
            assert_eq!(
                subsidy::halving(&activations, height).expect("in range"),
                zebra::halving(at, &net),
                "{context}"
            );
            for fees in [0, 1, 9, 10, 1_000, 3_333, u64::from(u32::MAX)] {
                assert_eq!(
                    subsidy::nsm_fee_contribution(&activations, height, fees),
                    zats(zebra::nsm_fee_contribution(at, &net, amount(fees))),
                    "{context} fees {fees}"
                );
            }
            assert!(!zebra::nsm_reissuance_is_active(at, &net), "{context}");
            let ours = Issuance::at(&activations, height, 0).expect("scheduled");
            let scheduled = zebra::block_subsidy(at, &net).expect("scheduled");
            assert_eq!(ours.subsidy, zats(scheduled), "{context}");
            assert_eq!(
                ours.founders,
                zats(zebra::founders_reward(&net, at)),
                "{context}"
            );
            assert_eq!(
                ours.miner_subsidy().expect("in range"),
                zats(zebra::miner_subsidy(at, &net, scheduled).expect("in range")),
                "{context}"
            );
        }
    }
}

/// What each block's other transactions pay, from the chain's own outputs.
fn fees(blocks: &[MockBlock]) -> Vec<u64> {
    let mut created: HashMap<([u8; 32], u32), u64> = HashMap::new();
    blocks
        .iter()
        .map(|block| {
            let mut fees = 0u64;
            for (position, tx) in block.block.transactions().iter().enumerate() {
                let txid = <[u8; 32]>::from(tx.txid);
                let mut out = 0u64;
                for (index, output) in (0u32..).zip(&tx.transparent.outputs) {
                    created.insert((txid, index), u64::from(output.value));
                    out += u64::from(output.value);
                }
                let spent: u64 = tx
                    .transparent
                    .inputs
                    .iter()
                    .filter_map(|input| {
                        created.remove(&(<[u8; 32]>::from(input.prev_txid), input.prev_index))
                    })
                    .sum();
                if position > 0 && spent > 0 {
                    fees += spent - out;
                }
            }
            fees
        })
        .collect()
}

/// zebra's subsidy and miner-fee consensus checks pass on every block the
/// builder makes before v7: the founders' reward where it is due, and from
/// NU6 a claim of exactly the subsidy and the miner's share of the fees.
#[test]
fn zebra_accepts_the_coinbases() {
    for activations in schedules() {
        if activations.since(Upgrade::Nu8).is_some() {
            continue;
        }
        let net = network(&activations);
        let blocks = (0..60)
            .fold(
                ChainBuilder::with(NodeFacts::regtest(), activations.clone()).matured(),
                |builder, n| builder.block(BlockSpec::spends(n % 4).chained(n % 2)),
            )
            .into_blocks();
        let fees = fees(&blocks);
        assert!(fees.contains(&(4 * FEE)), "{fees:?}");
        for (block, fees) in blocks.iter().zip(fees).skip(1) {
            let height = u32::from(block.height());
            let context = format!("{activations:?} at {height}");
            let raw = block.raw.as_ref().expect("built with bytes");
            let parsed = Block::zcash_deserialize(raw.block.as_slice()).expect("zebra parses it");
            let at = ZebraHeight(height);
            let scheduled = zebra::block_subsidy(at, &net).expect("scheduled");
            let deferred = zebra::subsidy_is_valid(&parsed, &net, scheduled)
                .unwrap_or_else(|error| panic!("{context}: subsidy: {error}"));
            zebra::miner_fees_are_valid(
                &parsed.transactions[0],
                at,
                amount(fees),
                scheduled,
                deferred,
                &net,
            )
            .unwrap_or_else(|error| panic!("{context}: miner fees: {error}"));
        }
    }
}

/// The figures zebrad 7.3.0 and Zakura `d38a60ec1` produced on Regtest
/// (2026-12-10) with this schedule, a deferred stream of 12 hundredths from
/// NU6, an FDLDF stream of 8 from NU8 and a disbursement of 1: what each
/// coinbase pays and the lockbox pools after it. zebrad ran to NU7 only.
/// The `fdldf` pool is listed empty before NU8, as zebrad 8 and Zakura
/// 1.9.3 list it.
#[tokio::test]
async fn the_chain_is_the_one_both_validators_mined() {
    use zaino_primitives::types::BlockVerbosity;
    use zaino_source::OneShotGetBlockVerbose as _;
    let activations = Activations::through(Upgrade::Nu7, 1)
        .at(Upgrade::Nu8, 8)
        .with_lockbox_streams(crate::LockboxStreams {
            deferred: 12,
            fdldf: 8,
        });
    let chain = ChainBuilder::with(NodeFacts::regtest(), activations)
        .blocks(10)
        .build();
    // height, the coinbase's outputs in total, the lockbox and FDLDF pools
    let mined = [
        (1, 550_000_000, 75_000_000, Some(0)),
        (2, 183_333_334 + 1, 99_999_998, Some(0)),
        (3, 183_333_334, 124_999_997, Some(0)),
        (8, 166_666_668, 249_999_992, Some(16_666_666)),
        (10, 166_666_668, 299_999_990, Some(49_999_998)),
    ];
    for (height, paid, lockbox, fdldf) in mined {
        let at = Height::try_from(height).expect("small");
        let block = chain.block_at(height).expect("built");
        let coinbase = &block.block.transactions()[0];
        let outputs = coinbase.transparent.outputs.iter();
        assert_eq!(
            outputs.map(|output| u64::from(output.value)).sum::<u64>(),
            paid,
            "{height}"
        );
        let verbose = chain
            .get_block_verbose(at, BlockVerbosity::TransactionIds)
            .await
            .expect("answered");
        let pool = |id: &str| {
            let pool = verbose.value_pools.iter().find(|pool| pool.id == id);
            pool.map(|pool| u64::from(pool.chain_value))
        };
        assert_eq!(pool("lockbox"), Some(lockbox), "{height}");
        assert_eq!(pool("fdldf"), fdldf, "{height}");
    }
    // the disbursement is the NU6.1 block's last output
    let disbursed = chain.block_at(2).expect("built");
    let last = disbursed.block.transactions()[0].transparent.outputs.last();
    assert_eq!(
        last.map(|output| u64::from(output.value)),
        Some(crate::LOCKBOX_DISBURSEMENT)
    );
}

/// The issuance contract holds on a chain paying founders' rewards, and is
/// broken by a node whose subsidy is not its coinbases'.
#[tokio::test]
async fn the_issuance_contract_holds_from_the_founders_reward_on() {
    let builder = (0..40).fold(
        ChainBuilder::with(NodeFacts::regtest(), early()).matured(),
        |builder, n| builder.block(BlockSpec::spends(n % 3)),
    );
    let blocks = builder.clone().into_blocks();
    crate::contract::issuance(&builder.build())
        .await
        .expect("issuance");

    // the same blocks from a node on another schedule: Blossom from 1
    let mut facts = NodeFacts::regtest();
    facts.upgrades = early().at(Upgrade::Blossom, 1).upgrades();
    let other = crate::MockChain::new(facts, blocks);
    assert!(crate::contract::issuance(&other).await.is_err());
}

/// `getblocksubsidy` splits the schedule's subsidy as zebrad does, at any
/// height, the third halving of a schedule with NU7 included.
#[tokio::test]
async fn the_port_answers_the_schedule() {
    for activations in [Activations::default(), early()] {
        let net = network(&activations);
        let chain = ChainBuilder::with(NodeFacts::regtest(), activations)
            .blocks(3)
            .build();
        for height in [0, 1, 59, 60, 129, 130, 227, 228, 500, 5_000] {
            let at = ZebraHeight(height);
            let answered = chain
                .get_block_subsidy(Height::try_from(height).expect("small"))
                .await
                .expect("any height");
            let scheduled = zebra::block_subsidy(at, &net).expect("scheduled");
            assert_eq!(u64::from(answered.total_block_subsidy), zats(scheduled));
            assert_eq!(
                u64::from(answered.founders),
                zats(zebra::founders_reward(&net, at))
            );
            assert_eq!(
                u64::from(answered.miner),
                zats(zebra::miner_subsidy(at, &net, scheduled).expect("in range"))
            );
            let streams = zebra::funding_stream_values(at, &net, scheduled).expect("in range");
            let deferred = streams.get(&zebra::FundingStreamReceiver::Deferred);
            let deferred = deferred.map_or(0, |value| zats(*value));
            assert_eq!(streams.len(), usize::from(deferred > 0), "{height}");
            assert_eq!(u64::from(answered.lockbox_total), deferred, "{height}");
            let listed: Vec<_> = answered.lockbox_streams.iter().collect();
            match (deferred, listed.as_slice()) {
                (0, []) => {}
                (value, [stream]) => assert_eq!(
                    (stream.recipient.as_str(), u64::from(stream.value)),
                    ("Lockbox NU6", value)
                ),
                other => panic!("{height}: {other:?}"),
            }
            assert!(answered.funding_streams.is_empty());
        }
    }
    let activations = Activations::through(Upgrade::Nu7, 1);
    let net = network(&activations);
    let third_halving = (1..10_000)
        .find(|height| subsidy::halving(&activations, *height) == Ok(3))
        .expect("within reach");
    let chain = ChainBuilder::with(NodeFacts::regtest(), activations)
        .blocks(3)
        .build();
    for height in [third_halving - 1, third_halving, third_halving + 1] {
        let answered = chain
            .get_block_subsidy(Height::try_from(height).expect("small"))
            .await
            .expect("any height");
        let scheduled = zebra::block_subsidy(ZebraHeight(height), &net).expect("no reissuance");
        assert_eq!(u64::from(answered.total_block_subsidy), zats(scheduled));
    }
}
