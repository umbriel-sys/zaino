//! Transparent address reads answered locally (D-51): the store's effects to
//! its tip and the chain head's above it, shaped as the validator shapes them
//! and equal to its answers, without asking it.

mod common;

use common::{chain, height, rig, TIP};
use zaino_chain::{AddressRead as _, ChainView as _, ChainViewConfig, ChainViewError};
use zaino_primitives::types::{CoinAddress, Height, Network, TransparentAddress};
use zaino_source::UtxoPage;
use zaino_source_mock::{address_of, MockChain, MINER_SCRIPT, RECIPIENT_SCRIPT};

/// The store's tip: below it the store answers, above it the head.
const STORE_TOP: u32 = TIP - 50;

fn address(script: &[u8], network: Network) -> CoinAddress {
    TransparentAddress::try_new(address_of(script, network).expect("a standard script"))
        .expect("a valid address")
        .into()
}

const ADDRESS_PORTS: [&str; 4] = [
    "get_address_balance",
    "get_address_utxos",
    "get_address_txids",
    "get_address_deltas",
];

fn rejected<T>(result: &Result<T, ChainViewError>) -> bool {
    matches!(result, Err(ChainViewError::Rejected(_)))
}

fn invalid<T>(result: &Result<T, ChainViewError>, start: Height, end: Height) -> bool {
    matches!(result, Err(ChainViewError::InvalidRange { start: s, end: e }) if *s == start && *e == end)
}

fn asked(source: &MockChain) -> bool {
    source
        .call_log()
        .iter()
        .any(|call| ADDRESS_PORTS.contains(&call.port))
}

#[tokio::test]
async fn address_reads_match_the_validator() {
    let local = rig(chain())
        .store_to(STORE_TOP)
        .extended_head()
        .build()
        .await;
    // the head without extensions: every address read is the validator's
    let reference = rig(chain()).store_to(STORE_TOP).build().await;
    let source = chain();
    let snapshot = local
        .view_over(source.clone(), ChainViewConfig::default())
        .snapshot();
    let expected = reference.view().snapshot();

    let miner = address(&MINER_SCRIPT, Network::Regtest);
    let recipient = address(&RECIPIENT_SCRIPT, Network::Regtest);
    let queries = [
        vec![miner.clone()],
        vec![recipient.clone()],
        vec![miner.clone(), recipient.clone(), miner.clone()],
    ];
    let ranges = [
        (0, TIP),
        (1, STORE_TOP),
        (STORE_TOP - 5, STORE_TOP + 5),
        (STORE_TOP + 1, TIP),
        (TIP, TIP),
    ];
    for addresses in &queries {
        let balance = snapshot.address_balance(addresses).await.expect("answered");
        assert!(
            u64::from(balance.balance) > 0,
            "{addresses:?} hold something"
        );
        assert_eq!(
            balance,
            expected.address_balance(addresses).await.expect("answered"),
            "balance of {addresses:?}"
        );
        for page in [
            UtxoPage::default(),
            UtxoPage::new(height(150), 2).expect("in range"),
            UtxoPage::new(height(290), 0).expect("in range"),
        ] {
            let local = snapshot
                .address_utxos(addresses, page)
                .await
                .expect("answered");
            assert_eq!(
                local,
                expected
                    .address_utxos(addresses, page)
                    .await
                    .expect("answered"),
                "UTXOs of {addresses:?} {page:?}"
            );
            assert!(local.iter().all(|utxo| utxo.height >= page.start()));
            assert!(page
                .max_entries()
                .is_none_or(|max| local.len() <= max.get()));
        }
        for (start, end) in ranges {
            let (start, end) = (height(start), height(end));
            let deltas = snapshot
                .address_deltas(addresses, start, end)
                .await
                .expect("answered");
            assert_eq!(
                deltas,
                expected
                    .address_deltas(addresses, start, end)
                    .await
                    .expect("answered"),
                "deltas of {addresses:?} over {start}..={end}"
            );
            assert_eq!(
                snapshot
                    .address_txids(addresses, start, end)
                    .await
                    .expect("answered"),
                expected
                    .address_txids(addresses, start, end)
                    .await
                    .expect("answered"),
                "txids of {addresses:?} over {start}..={end}"
            );
        }
    }
    assert!(!asked(&source), "answered without the validator");
}

/// The validator's refusals are the local path's: an inverted range, an
/// address for another network; txids past the tip clamp to it on both.
#[tokio::test]
async fn address_reads_refuse_as_the_validator_does() {
    let local = rig(chain())
        .store_to(STORE_TOP)
        .extended_head()
        .build()
        .await;
    let reference = rig(chain()).store_to(STORE_TOP).build().await;
    let source = chain();
    let snapshot = local
        .view_over(source.clone(), ChainViewConfig::default())
        .snapshot();
    let expected = reference.view().snapshot();
    let miner = vec![address(&MINER_SCRIPT, Network::Regtest)];
    let foreign = vec![address(&MINER_SCRIPT, Network::Mainnet)];
    let (inverted, past) = ((height(10), height(5)), (height(1), height(TIP + 1)));
    let (start, end) = inverted;
    assert!(
        invalid(
            &snapshot.address_txids(&miner, start, end).await,
            start,
            end
        ),
        "local txids over {start}..={end}"
    );
    assert!(
        invalid(
            &expected.address_txids(&miner, start, end).await,
            start,
            end
        ),
        "validator txids over {start}..={end}"
    );
    let whole = snapshot
        .address_txids(&miner, height(1), height(TIP))
        .await
        .expect("answered");
    assert!(!whole.is_empty());
    for (start, end) in [past, (height(1), height(0))] {
        assert_eq!(
            snapshot
                .address_txids(&miner, start, end)
                .await
                .expect("clamped"),
            whole,
            "local txids over {start}..={end}"
        );
        assert_eq!(
            expected
                .address_txids(&miner, start, end)
                .await
                .expect("clamped"),
            whole,
            "validator txids over {start}..={end}"
        );
    }
    assert!(
        invalid(
            &snapshot.address_deltas(&miner, start, end).await,
            start,
            end
        ),
        "local deltas over {start}..={end}"
    );
    assert!(
        invalid(
            &expected.address_deltas(&miner, start, end).await,
            start,
            end
        ),
        "validator deltas over {start}..={end}"
    );
    let (start, end) = past;
    assert_eq!(
        snapshot.address_deltas(&miner, start, end).await.is_ok(),
        expected.address_deltas(&miner, start, end).await.is_ok(),
        "deltas over {start}..={end}"
    );
    assert!(rejected(&snapshot.address_balance(&foreign).await));
    assert!(rejected(&expected.address_balance(&foreign).await));
    assert!(rejected(
        &snapshot.address_utxos(&foreign, UtxoPage::default()).await
    ));
    assert!(rejected(
        &snapshot
            .address_deltas(&foreign, height(0), height(TIP))
            .await
    ));
    assert!(!asked(&source), "refused without the validator");
}

/// The manifest advertises local address history only where both halves
/// build it.
#[tokio::test]
async fn the_manifest_reports_address_history_from_both_halves() {
    use zaino_chain::{Answerable, ChainCapability};
    let mut config = ChainViewConfig::default();
    config.passthrough_enabled = false;
    let local = rig(chain())
        .store_to(STORE_TOP)
        .extended_head()
        .build()
        .await;
    assert_eq!(
        local
            .view_with(config.clone())
            .serviceability()
            .get(ChainCapability::AddressHistory),
        Answerable::ToHeight(height(TIP))
    );
    let plain = rig(chain()).store_to(STORE_TOP).build().await;
    assert_eq!(
        plain
            .view_with(config)
            .serviceability()
            .get(ChainCapability::AddressHistory),
        Answerable::Absent
    );
}

/// Rows of address history (receives and spends) for `script` at heights
/// `1..=through`, read off the chain: genesis outputs are in no history.
fn history_rows(chain: &MockChain, script: &[u8], through: u32) -> usize {
    let blocks: Vec<_> = (1..=through)
        .map(|h| common::block_at(chain, h).block)
        .collect();
    let created: std::collections::HashMap<_, _> = blocks
        .iter()
        .flat_map(|block| block.transactions().to_vec())
        .flat_map(|tx| {
            (0u32..)
                .zip(tx.transparent.outputs)
                .map(move |(index, output)| ((tx.txid, index), output.script))
        })
        .collect();
    let receives = created
        .values()
        .filter(|paid| paid.as_bytes() == script)
        .count();
    let spends = blocks
        .iter()
        .flat_map(|block| block.transactions().to_vec())
        .flat_map(|tx| tx.transparent.inputs)
        .filter(|input| {
            created
                .get(&(input.prev_txid, input.prev_index))
                .is_some_and(|paid| paid.as_bytes() == script)
        })
        .count();
    receives + spends
}

/// Each limit counts what its answer holds, not the history read for it: a
/// balance has none, UTXOs count the unspent outputs, txids the transactions
/// and deltas the rows. At the limit the answer is the validator's, read in
/// pages no larger than the limit; one past it is refused, not truncated and
/// not sent to the validator (K-01).
#[tokio::test]
async fn each_address_limit_counts_what_is_answered() {
    let local = rig(chain())
        .store_to(STORE_TOP)
        .extended_head()
        .build()
        .await;
    let reference = rig(chain()).store_to(STORE_TOP).build().await;
    let expected = reference.view().snapshot();
    let source = chain();
    let limited = |rows| {
        local
            .view_over(
                source.clone(),
                ChainViewConfig::default().with_max_address_scan_rows(rows),
            )
            .snapshot()
    };
    let (from, to) = (height(1), height(TIP));
    let miner = address(&MINER_SCRIPT, Network::Regtest);
    let recipient = address(&RECIPIENT_SCRIPT, Network::Regtest);

    for (addresses, scripts) in [
        (vec![miner.clone()], vec![&MINER_SCRIPT[..]]),
        (vec![recipient.clone()], vec![&RECIPIENT_SCRIPT[..]]),
        (
            vec![miner, recipient],
            vec![&MINER_SCRIPT[..], &RECIPIENT_SCRIPT[..]],
        ),
    ] {
        let rows: usize = scripts
            .iter()
            .map(|script| history_rows(&local.chain, script, TIP))
            .sum();
        for pages in [1, 2, 7, rows] {
            assert_eq!(
                limited(pages)
                    .address_balance(&addresses)
                    .await
                    .expect("no limit"),
                expected
                    .address_balance(&addresses)
                    .await
                    .expect("answered"),
                "balance in pages of {pages}"
            );
        }

        let utxos = expected
            .address_utxos(&addresses, UtxoPage::default())
            .await
            .expect("answered");
        // coins spent later in the history do not count, however many
        let within = limited(utxos.len())
            .address_utxos(&addresses, UtxoPage::default())
            .await;
        assert_eq!(within.expect("at the limit"), utxos);
        let past = limited(utxos.len() - 1)
            .address_utxos(&addresses, UtxoPage::default())
            .await;
        assert!(rejected(&past), "{past:?}");

        let txids = expected
            .address_txids(&addresses, from, to)
            .await
            .expect("answered");
        let within = limited(txids.len())
            .address_txids(&addresses, from, to)
            .await;
        assert_eq!(within.expect("at the limit"), txids);
        let past = limited(txids.len() - 1)
            .address_txids(&addresses, from, to)
            .await;
        assert!(rejected(&past), "{past:?}");

        let deltas = expected
            .address_deltas(&addresses, from, to)
            .await
            .expect("answered");
        assert_eq!(deltas.len(), rows);
        let within = limited(rows).address_deltas(&addresses, from, to).await;
        assert_eq!(within.expect("at the limit"), deltas);
        let past = limited(rows - 1).address_deltas(&addresses, from, to).await;
        assert!(rejected(&past), "{past:?}");
    }
    assert!(!asked(&source), "the validator is never asked");
}

/// An address whose history is longer than the limit is still served where
/// what it holds is not.
#[tokio::test]
async fn a_long_history_with_few_unspent_outputs_is_answered() {
    let local = rig(chain())
        .store_to(STORE_TOP)
        .extended_head()
        .build()
        .await;
    let reference = rig(chain()).store_to(STORE_TOP).build().await;
    let source = chain();
    let miner = vec![address(&MINER_SCRIPT, Network::Regtest)];
    let rows = history_rows(&local.chain, &MINER_SCRIPT, TIP);
    let answered = local
        .view_over(
            source.clone(),
            ChainViewConfig::default().with_max_address_scan_rows(rows - 1),
        )
        .snapshot()
        .address_utxos(&miner, UtxoPage::default())
        .await
        .expect("fewer are unspent than the history has rows");
    assert_eq!(
        answered,
        reference
            .view()
            .snapshot()
            .address_utxos(&miner, UtxoPage::default())
            .await
            .expect("answered")
    );
    assert!(answered.len() < rows);
    assert!(!asked(&source), "the validator is never asked");
}
