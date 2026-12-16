//! The address index: balance, UTXOs, txids, deltas.
//!
//! As zcashd's insight index and the zebra adapter's synthesis of it answer:
//! over the confirmed best chain (no mempool) without the genesis block's
//! outputs, which no index holds (they are never spendable); a malformed or TEX address is
//! the port's `InvalidAddress`; an answer over
//! [`zaino_source::MAX_ADDRESS_QUERY_RESULTS`] is `TooManyResults`.

use std::collections::BTreeSet;

use zaino_primitives::types::{
    AddressBalance, AddressDelta, CoinAddress, Height, Network, SignedZatoshis, TransactionId,
    TransparentAddress, TransparentLock, Utxo, Zatoshis, ZatoshisFlowSum,
};
use zaino_source::{
    GetAddressBalanceError, GetAddressDeltasError, GetAddressTxidsError, GetAddressUtxosError,
    QueryError, MAX_ADDRESS_QUERY_RESULTS,
};

use super::fault;
use super::ledger::{address_of, Ledger};
use super::pq::{lookup, lookup_address, PqLedger};
use crate::chain::Served;
use crate::{CallArg, MockChain};

/// The requested addresses, validated as the port defines: transparent, and
/// for the node's network.
fn requested<E: std::fmt::Debug + std::fmt::Display>(
    addresses: Vec<String>,
    network: Network,
    invalid: impl Fn(String) -> E,
) -> Result<BTreeSet<String>, QueryError<E>> {
    addresses
        .into_iter()
        .map(
            |address| match TransparentAddress::try_new(address.clone()) {
                Ok(parsed) if parsed.is_for(network) => Ok(address),
                Ok(_) => Err(QueryError::Domain(invalid(format!(
                    "an address for another network: {address}"
                )))),
                // a PQ lookup address, held under its canonical spelling
                Err(why) => super::pq::requested(&address, network).ok_or_else(|| {
                    QueryError::Domain(invalid(format!(
                        "invalid transparent address `{address}`: {why}"
                    )))
                }),
            },
        )
        .collect()
}

fn addresses_arg(addresses: &[String], range: Option<(Height, Height)>) -> CallArg {
    CallArg::Addresses {
        addresses: addresses.to_vec(),
        range,
    }
}

fn capped<E>(rows: usize, too_many: impl FnOnce(usize) -> E) -> Result<(), QueryError<E>>
where
    E: std::fmt::Debug + std::fmt::Display,
{
    match rows > MAX_ADDRESS_QUERY_RESULTS {
        true => Err(QueryError::Domain(too_many(MAX_ADDRESS_QUERY_RESULTS))),
        false => Ok(()),
    }
}

fn address<E: std::fmt::Debug + std::fmt::Display>(
    encoded: String,
) -> Result<TransparentAddress, QueryError<E>> {
    TransparentAddress::try_new(encoded).map_err(|why| fault(why.to_string()))
}

impl zaino_source::OneShotGetAddressBalance for MockChain {
    /// `balance` = the unspent outputs paying the addresses; `received` = every
    /// output that ever paid them.
    async fn get_address_balance(
        &self,
        addresses: Vec<String>,
    ) -> Result<AddressBalance, QueryError<GetAddressBalanceError>> {
        let served = self
            .enter("get_address_balance", addresses_arg(&addresses, None))
            .await?;
        let network = served.facts().network;
        let wanted = requested(addresses, network, GetAddressBalanceError::InvalidAddress)?;
        let ledger = Ledger::of(&served);
        let mut received = Vec::new();
        let mut unspent = Vec::new();
        for (outpoint, created) in &ledger.outputs {
            let pays = created.height != Height::GENESIS
                && address_of(created.output.script.as_bytes(), network)
                    .is_some_and(|address| wanted.contains(&address));
            if !pays {
                continue;
            }
            received.push(created.output.value);
            if !ledger.spenders.contains_key(outpoint) {
                unspent.push(created.output.value);
            }
        }
        let pq = PqLedger::of(&served);
        for (outpoint, created) in &pq.coins {
            if !lookup(created.output.lock, network).is_some_and(|a| wanted.contains(&a)) {
                continue;
            }
            received.push(created.output.value);
            if !pq.spenders.contains_key(outpoint) {
                unspent.push(created.output.value);
            }
        }
        Ok(AddressBalance {
            balance: Zatoshis::sum_balances(unspent.into_iter())
                .ok_or_else(|| fault("unspent outputs past the supply"))?,
            received: ZatoshisFlowSum::try_accumulate(received.into_iter())
                .ok_or_else(|| fault("received flow overflowed"))?,
        })
    }
}

impl zaino_source::OneShotGetAddressUtxos for MockChain {
    /// Unspent outputs paying the addresses, by (height, position, index),
    /// paged as zebrad pages them.
    async fn get_address_utxos(
        &self,
        addresses: Vec<String>,
        page: zaino_source::UtxoPage,
    ) -> Result<Vec<Utxo>, QueryError<GetAddressUtxosError>> {
        let served = self
            .enter("get_address_utxos", addresses_arg(&addresses, None))
            .await?;
        let network = served.facts().network;
        let wanted = requested(addresses, network, GetAddressUtxosError::InvalidAddress)?;
        let ledger = Ledger::of(&served);
        let mut rows: Vec<_> = ledger
            .outputs
            .iter()
            .filter(|(outpoint, created)| {
                created.height != Height::GENESIS && !ledger.spenders.contains_key(outpoint)
            })
            .filter_map(|(outpoint, created)| {
                let encoded = address_of(created.output.script.as_bytes(), network)?;
                wanted
                    .contains(&encoded)
                    .then_some((outpoint, created, encoded))
            })
            .collect();
        rows.sort_by_key(|((_, index), created, _)| (created.height, created.position, *index));
        let mut utxos = rows
            .into_iter()
            .map(|((txid, index), created, encoded)| {
                Ok((
                    (created.height, created.position, *index),
                    Utxo {
                        address: address(encoded)?.into(),
                        txid: *txid,
                        output_index: *index,
                        lock: TransparentLock::Script(created.output.script.clone()),
                        satoshis: created.output.value,
                        height: created.height,
                    },
                ))
            })
            .collect::<Result<Vec<_>, QueryError<GetAddressUtxosError>>>()?;
        // PQ coins: the lookup address, the lock in place of a script, the
        // shared output index; both kinds in one chain order
        let pq = PqLedger::of(&served);
        for ((txid, index), created) in &pq.coins {
            let unspent = !pq.spenders.contains_key(&(*txid, *index));
            let named = lookup_address(created.output.lock, network)
                .filter(|address| unspent && wanted.contains(address.as_str()));
            if let Some(address) = named {
                utxos.push((
                    (created.height, created.position, *index),
                    Utxo {
                        address: CoinAddress::Pq(address),
                        txid: *txid,
                        output_index: *index,
                        lock: TransparentLock::Pq(created.output.lock),
                        satoshis: created.output.value,
                        height: created.height,
                    },
                ));
            }
        }
        utxos.sort_by_key(|(order, _)| *order);
        let utxos = utxos.into_iter().map(|(_, utxo)| utxo).collect();
        page.select(utxos, |utxo| utxo.height)
            .map_err(|limit| QueryError::Domain(GetAddressUtxosError::TooManyResults { limit }))
    }
}

/// zebrad's `build_height_range` over the served chain: bounds clamp to the
/// tip and an end of 0 is the tip; `None` when the start is then above the end.
fn clamped_range(served: &Served<'_>, start: Height, end: Height) -> Option<(Height, Height)> {
    let tip = served
        .tip_height()
        .and_then(|tip| Height::try_from(tip).ok())
        .unwrap_or(Height::GENESIS);
    let start = start.min(tip);
    let end = match end {
        Height::GENESIS => tip,
        end => end.min(tip),
    };
    (start <= end).then_some((start, end))
}

/// Each transaction in `start..=end` touching the addresses, in chain order,
/// with its height and position.
fn touching(
    served: &Served<'_>,
    ledger: &Ledger,
    wanted: &BTreeSet<String>,
    start: Height,
    end: Height,
) -> Vec<(Height, u32, TransactionId)> {
    let network = served.facts().network;
    let pays = |script: &[u8]| address_of(script, network).is_some_and(|a| wanted.contains(&a));
    let pq = PqLedger::of(served);
    let pq = &pq;
    served
        .best_chain()
        .filter(|block| {
            block.height() != Height::GENESIS && block.height() >= start && block.height() <= end
        })
        .flat_map(|block| {
            (0u32..)
                .zip(block.block.transactions())
                .filter_map(move |(position, tx)| {
                    let credits = tx
                        .transparent
                        .outputs
                        .iter()
                        .any(|out| pays(out.script.as_bytes()));
                    let debits = tx.transparent.inputs.iter().any(|input| {
                        ledger
                            .outputs
                            .get(&(input.prev_txid, input.prev_index))
                            .is_some_and(|created| pays(created.output.script.as_bytes()))
                    });
                    (credits || debits || pq.touches(tx, wanted, network)).then_some((
                        block.height(),
                        position,
                        tx.txid,
                    ))
                })
        })
        .collect()
}

impl zaino_source::OneShotGetAddressTxids for MockChain {
    /// Transactions paying or spending from the addresses in `start..=end`,
    /// in chain order, the range read as zebrad reads it: clamped to the
    /// tip, an end of 0 the tip; then inverted is `InvalidRange`.
    async fn get_address_txids(
        &self,
        addresses: Vec<String>,
        start: Height,
        end: Height,
    ) -> Result<Vec<TransactionId>, QueryError<GetAddressTxidsError>> {
        let served = self
            .enter(
                "get_address_txids",
                addresses_arg(&addresses, Some((start, end))),
            )
            .await?;
        let Some((start, end)) = clamped_range(&served, start, end) else {
            return Err(QueryError::Domain(GetAddressTxidsError::InvalidRange {
                start,
                end,
            }));
        };
        let wanted = requested(
            addresses,
            served.facts().network,
            GetAddressTxidsError::InvalidAddress,
        )?;
        let ledger = Ledger::of(&served);
        let txids = touching(&served, &ledger, &wanted, start, end);
        capped(txids.len(), |limit| GetAddressTxidsError::TooManyResults {
            limit,
        })?;
        Ok(txids.into_iter().map(|(_, _, txid)| txid).collect())
    }
}

impl zaino_source::OneShotGetAddressDeltas for MockChain {
    /// Credits (each output paying an address, under the output's index) and
    /// debits (each input spending such an output, its value negated, under
    /// the input's index), by (height, position, index), a credit before a
    /// debit at the same index; an inverted range is `InvalidRange`.
    async fn get_address_deltas(
        &self,
        addresses: Vec<String>,
        start: Height,
        end: Height,
    ) -> Result<Vec<AddressDelta>, QueryError<GetAddressDeltasError>> {
        let served = self
            .enter(
                "get_address_deltas",
                addresses_arg(&addresses, Some((start, end))),
            )
            .await?;
        if start > end {
            return Err(QueryError::Domain(GetAddressDeltasError::InvalidRange {
                start,
                end,
            }));
        }
        let network = served.facts().network;
        let wanted = requested(addresses, network, GetAddressDeltasError::InvalidAddress)?;
        let ledger = Ledger::of(&served);
        let pq = PqLedger::of(&served);
        let located = touching(&served, &ledger, &wanted, start, end);
        capped(located.len(), |limit| {
            GetAddressDeltasError::TooManyResults { limit }
        })?;
        let mut deltas = Vec::new();
        for (height, position, txid) in located {
            let Some(tx) = served.at(height).and_then(|block| {
                block
                    .block
                    .transactions()
                    .get(usize::try_from(position).ok()?)
            }) else {
                continue;
            };
            let mut push = |index: u32, value: Zatoshis, debit: bool, script: &[u8]| {
                let Some(encoded) = address_of(script, network).filter(|a| wanted.contains(a))
                else {
                    return Ok(());
                };
                let value = i64::try_from(u64::from(value)).map_err(|_| fault("value past i64"))?;
                deltas.push(AddressDelta {
                    satoshis: SignedZatoshis::try_new(if debit { -value } else { value })
                        .map_err(|why| fault(why.to_string()))?,
                    txid,
                    index,
                    height,
                    address: address(encoded)?.into(),
                    block_index: Some(position),
                });
                Ok::<(), QueryError<GetAddressDeltasError>>(())
            };
            for (index, output) in (0u32..).zip(&tx.transparent.outputs) {
                push(index, output.value, false, output.script.as_bytes())?;
            }
            for (index, input) in (0u32..).zip(&tx.transparent.inputs) {
                if let Some(created) = ledger.outputs.get(&(input.prev_txid, input.prev_index)) {
                    push(
                        index,
                        created.output.value,
                        true,
                        created.output.script.as_bytes(),
                    )?;
                }
            }
            // a PQ credit at its shared output index, a PQ debit at its
            // position among the PQ inputs
            let credits = super::pq::pq_outputs(tx).map(|(index, output)| (index, output, false));
            let debits = (0u32..)
                .zip(&tx.transparent.pq_inputs)
                .filter_map(|(index, input)| {
                    let created = pq.coins.get(&(input.prev_txid, input.prev_index))?;
                    Some((index, created.output, true))
                });
            for (index, output, debit) in credits.chain(debits) {
                let Some(address) = lookup_address(output.lock, network)
                    .filter(|address| wanted.contains(address.as_str()))
                else {
                    continue;
                };
                let value =
                    i64::try_from(u64::from(output.value)).map_err(|_| fault("value past i64"))?;
                deltas.push(AddressDelta {
                    satoshis: SignedZatoshis::try_new(if debit { -value } else { value })
                        .map_err(|why| fault(why.to_string()))?,
                    txid,
                    index,
                    height,
                    address: CoinAddress::Pq(address),
                    block_index: Some(position),
                });
            }
        }
        // at one index a credit leads a debit, and a legacy input a PQ input
        deltas.sort_by_key(|delta| {
            (
                delta.height,
                delta.block_index,
                delta.index,
                delta.satoshis.as_i64() < 0,
                matches!(delta.address, CoinAddress::Pq(_)),
            )
        });
        Ok(deltas)
    }
}
