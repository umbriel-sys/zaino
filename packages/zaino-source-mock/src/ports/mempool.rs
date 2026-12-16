//! Transactions and the mempool.

use std::collections::{HashMap, HashSet};
use std::convert::Infallible;

use zaino_primitives::types::rpc::{MempoolEntryVerbose, TransactionVerbosity};
use zaino_primitives::types::{BlockHash, Height, TransactionId, Zatoshis};
use zaino_source::{
    GetMempoolMetadataError, GetMempoolTxidsError, GetMempoolVerboseError,
    GetRawMempoolTransactionError, GetTransactionError, MempoolTxMeta, QueryError,
    TransactionAnswer,
};

use super::{fault, refused};
use crate::{CallArg, MockChain};

impl zaino_source::OneShotGetTransaction for MockChain {
    /// `txid`'s bytes, or zebrad's object for where it is; a transaction the
    /// chain was built without bytes for is a fault, never empty bytes.
    async fn get_transaction(
        &self,
        txid: TransactionId,
        verbosity: TransactionVerbosity,
    ) -> Result<TransactionAnswer, QueryError<GetTransactionError>> {
        let served = self
            .enter("get_transaction", CallArg::Transaction { txid, verbosity })
            .await?;
        let Some((bytes, block)) = served.found(txid) else {
            return refused(GetTransactionError::NotFound(txid));
        };
        let bytes = bytes.ok_or_else(|| fault(format!("transaction {txid} has no bytes")))?;
        match verbosity {
            TransactionVerbosity::Raw => Ok(TransactionAnswer::Raw(bytes)),
            TransactionVerbosity::Object => {
                super::tx_objects::transaction_object(&served, txid, &bytes, block)
                    .map(|object| TransactionAnswer::Object(Box::new(object)))
            }
        }
    }
}

impl MockChain {
    /// The JSON zebrad's verbose `getrawtransaction` answers for `txid`,
    /// from zebra's own builder; `None` for a transaction it does not hold.
    /// Not a port call: nothing is logged.
    pub fn zebrad_transaction(&self, txid: TransactionId) -> Option<serde_json::Value> {
        let served = self.view();
        let (bytes, block) = served.found(txid)?;
        let object =
            super::tx_objects::zebrad_object::<GetTransactionError>(&served, txid, &bytes?, block)
                .ok()?;
        serde_json::to_value(&object).ok()
    }
}

impl zaino_source::OneShotGetMempoolTxids for MockChain {
    /// The mempool's txids in zebrad's order: ascending as displayed.
    async fn get_mempool_txids(
        &self,
    ) -> Result<Vec<TransactionId>, QueryError<GetMempoolTxidsError>> {
        let served = self.enter("get_mempool_txids", CallArg::None).await?;
        let mut txids: Vec<TransactionId> = served
            .mempool()
            .into_iter()
            .map(|(tx, _)| tx.txid)
            .collect();
        txids.sort_by_key(|txid| {
            let mut displayed = <[u8; 32]>::from(*txid);
            displayed.reverse();
            displayed
        });
        Ok(txids)
    }
}

impl zaino_source::OneShotGetMempoolMetadata for MockChain {
    /// Every transaction entered at the mempool height, at that block's
    /// time (the mock's clock), as zebrad's verbose listing carries `time`.
    async fn get_mempool_metadata(
        &self,
    ) -> Result<Vec<MempoolTxMeta>, QueryError<GetMempoolMetadataError>> {
        let served = self.enter("get_mempool_metadata", CallArg::None).await?;
        let Some(tip) = served
            .mempool_height()
            .and_then(|height| served.at(Height::try_from(height).ok()?))
        else {
            return refused(GetMempoolMetadataError::Unavailable);
        };
        let (height, time) = (tip.height(), i64::from(tip.block.header.time));
        Ok(served
            .mempool()
            .into_iter()
            .map(|(tx, _)| MempoolTxMeta {
                txid: tx.txid,
                entry_height: height,
                entry_time: Some(time),
            })
            .collect())
    }
}

impl zaino_source::OneShotGetMempoolVerbose for MockChain {
    /// zebrad's verbose listing: each transaction's size and fee, the entry
    /// height and time of [`get_mempool_metadata`], the mempool transactions
    /// it spends from, and its own figures summed with those of the mempool
    /// transactions spending from it. A v7 transaction pays its stated fee;
    /// another pays what its transparent side leaves and its pools release.
    ///
    /// [`get_mempool_metadata`]: zaino_source::OneShotGetMempoolMetadata::get_mempool_metadata
    async fn get_mempool_verbose(
        &self,
    ) -> Result<Vec<MempoolEntryVerbose>, QueryError<GetMempoolVerboseError>> {
        let served = self.enter("get_mempool_verbose", CallArg::None).await?;
        let Some(tip) = served
            .mempool_height()
            .and_then(|height| served.at(Height::try_from(height).ok()?))
        else {
            return refused(GetMempoolVerboseError::Unavailable);
        };
        let (height, time) = (tip.height(), i64::from(tip.block.header.time));
        let mempool = served.mempool();
        let chain = served
            .best_chain()
            .flat_map(|block| block.block.transactions());
        let values: HashMap<_, i128> = chain
            .chain(mempool.iter().map(|(tx, _)| tx))
            .flat_map(|tx| {
                tx.transparent
                    .coins()
                    .map(|(index, coin)| ((tx.txid, index), i128::from(u64::from(coin.value()))))
            })
            .collect();
        let pending: HashSet<TransactionId> = mempool.iter().map(|(tx, _)| tx.txid).collect();

        // each transaction's size, fee and the mempool transactions it spends
        let mut own = Vec::with_capacity(mempool.len());
        for (tx, bytes) in &mempool {
            let txid = tx.txid;
            let bytes = bytes
                .as_ref()
                .ok_or_else(|| fault(format!("mempool transaction {txid} has no bytes")))?;
            let spends = || {
                tx.transparent
                    .inputs
                    .iter()
                    .chain(&tx.transparent.pq_inputs)
            };
            let fee = match &tx.v7 {
                Some(v7) => v7.fee_paid().map_err(|e| fault(format!("{txid}: {e}")))?,
                None => {
                    let mut paid: i128 = tx.transparent.coins().fold(0, |paid, (_, coin)| {
                        paid - i128::from(u64::from(coin.value()))
                    });
                    for input in spends() {
                        paid += values
                            .get(&(input.prev_txid, input.prev_index))
                            .ok_or_else(|| fault(format!("{txid} spends an unknown output")))?;
                    }
                    paid += i128::from(tx.sapling.value_balance.as_i64())
                        + i128::from(tx.orchard.value_balance.as_i64())
                        + i128::from(tx.ironwood.value_balance.as_i64());
                    u64::try_from(paid)
                        .ok()
                        .and_then(|paid| Zatoshis::new(paid).ok())
                        .ok_or_else(|| fault(format!("{txid} pays a fee of {paid}")))?
                }
            };
            let mut depends = Vec::new();
            for input in spends() {
                if pending.contains(&input.prev_txid) && !depends.contains(&input.prev_txid) {
                    depends.push(input.prev_txid);
                }
            }
            own.push((txid, bytes.len() as u64, fee, depends));
        }

        let mut entries = Vec::with_capacity(own.len());
        for (txid, size, fee, depends) in &own {
            let (mut count, mut sizes, mut fees) = (1u64, *size, u64::from(*fee));
            for (_, size, fee, _) in own.iter().filter(|(_, _, _, on)| on.contains(txid)) {
                let summed = (
                    count.checked_add(1),
                    sizes.checked_add(*size),
                    fees.checked_add(u64::from(*fee)),
                );
                let (Some(more), Some(larger), Some(paid)) = summed else {
                    return Err(fault(format!("{txid}: descendant figures overflow")));
                };
                (count, sizes, fees) = (more, larger, paid);
            }
            entries.push(MempoolEntryVerbose {
                txid: *txid,
                size: *size,
                fee: *fee,
                modified_fee: *fee,
                time,
                height,
                descendant_count: count,
                descendant_size: sizes,
                descendant_fees: Zatoshis::new(fees)
                    .map_err(|e| fault(format!("{txid}: descendant fees: {e}")))?,
                depends: depends.clone(),
            });
        }
        Ok(entries)
    }
}

impl zaino_source::OneShotGetRawMempoolTransaction for MockChain {
    async fn get_raw_mempool_transaction(
        &self,
        txid: TransactionId,
    ) -> Result<Vec<u8>, QueryError<GetRawMempoolTransactionError>> {
        let served = self
            .enter("get_raw_mempool_transaction", CallArg::Txid(txid))
            .await?;
        match served.mempool().into_iter().find(|(tx, _)| tx.txid == txid) {
            Some((_, Some(bytes))) => Ok(bytes),
            Some((_, None)) => Err(fault(format!("mempool transaction {txid} has no bytes"))),
            None => refused(GetRawMempoolTransactionError::NotFound(txid)),
        }
    }
}

impl zaino_source::OneShotGetMempoolSourceTip for MockChain {
    /// The tip the mempool ports serve at (held behind by
    /// [`MockChain::mine_ahead_of_mempool`]).
    async fn get_mempool_source_tip(&self) -> Result<(BlockHash, Height), QueryError<Infallible>> {
        let served = self.enter("get_mempool_source_tip", CallArg::None).await?;
        served
            .mempool_height()
            .and_then(|height| served.at(Height::try_from(height).ok()?))
            .map(|block| (block.hash(), block.height()))
            .ok_or_else(|| fault("no chain to serve the mempool from"))
    }
}
