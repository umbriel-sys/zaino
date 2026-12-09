//! Value accounting over a decoded transaction: which coin an outpoint
//! names, the transparent delta, and the fee, explicit (v7) or implicit.

use zaino_primitives::types::{
    PositiveFeeDelta, SignedZatoshis, Transaction, TransparentCoin, TransparentData, Zatoshis,
};

/// Why a transaction's values do not account.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AccountingError {
    /// Spent coins do not pair one-to-one with the inputs of both lists.
    #[error("{coins} spent coins for {inputs} transparent inputs")]
    SpentCoins {
        /// Legacy and PQ inputs.
        inputs: usize,
        /// The coins given.
        coins: usize,
    },
    /// A sum left the range of an amount.
    #[error("value sum out of range")]
    Overflow,
    /// The transaction's outputs exceed its inputs.
    #[error("negative fee {0}")]
    NegativeFee(i128),
    /// A v7 fee delta of the wrong sign.
    #[error(transparent)]
    FeeDelta(#[from] PositiveFeeDelta),
}

/// The coin output `index` of `transparent` creates, in the one outpoint
/// space both kinds share: legacy outputs first, then PQ outputs (ZIP 273).
pub fn coin(transparent: &TransparentData, index: u32) -> Option<TransparentCoin> {
    let index = usize::try_from(index).ok()?;
    match transparent.outputs.get(index) {
        Some(output) => Some(TransparentCoin::Legacy(output.clone())),
        None => {
            let index = index.checked_sub(transparent.outputs.len())?;
            let output = transparent.pq_outputs.get(index)?;
            Some(TransparentCoin::Pq(*output))
        }
    }
}

/// The transparent bundle's change to the transaction's value pool: what
/// `spent` holds less the outputs, legacy and PQ. `spent` is the coins of
/// the legacy inputs then the PQ inputs, in order. A v7 transaction states
/// this as its transparent delta; a validator checks the two agree.
pub fn transparent_delta(
    tx: &Transaction,
    spent: &[TransparentCoin],
) -> Result<SignedZatoshis, AccountingError> {
    let transparent = &tx.transparent;
    let inputs = transparent
        .inputs
        .len()
        .saturating_add(transparent.pq_inputs.len());
    if spent.len() != inputs {
        return Err(AccountingError::SpentCoins {
            inputs,
            coins: spent.len(),
        });
    }
    fn sum(mut values: impl Iterator<Item = Zatoshis>) -> Option<i128> {
        values.try_fold(0i128, |total, value| {
            total.checked_add(i128::from(u64::from(value)))
        })
    }
    let spent = sum(spent.iter().map(TransparentCoin::value));
    let legacy = transparent.outputs.iter().map(|output| output.value);
    let pq = transparent.pq_outputs.iter().map(|output| output.value);
    let created = sum(legacy.chain(pq));
    spent
        .zip(created)
        .and_then(|(spent, created)| spent.checked_sub(created))
        .and_then(|delta| i64::try_from(delta).ok())
        .and_then(|delta| SignedZatoshis::try_new(delta).ok())
        .ok_or(AccountingError::Overflow)
}

/// The fee a non-coinbase transaction pays. v7 states it (the negated fee
/// delta) and `spent` is not read; before v7 it is implied: the transparent
/// delta plus every shielded pool's balance.
///
/// A pre-v7 coinbase pays no fee and must not be asked: its inputs are not
/// spent coins, and only its block position tells it apart here.
pub fn fee(tx: &Transaction, spent: &[TransparentCoin]) -> Result<Zatoshis, AccountingError> {
    if let Some(v7) = &tx.v7 {
        return Ok(v7.fee_paid()?);
    }
    let balances = tx.pool_balances();
    let pools = [
        balances.sprout,
        balances.sapling,
        balances.orchard,
        balances.ironwood,
    ];
    let transparent = i128::from(transparent_delta(tx, spent)?.as_i64());
    let total = pools
        .into_iter()
        .flatten()
        .try_fold(transparent, |total, balance| {
            total.checked_add(i128::from(balance.as_i64()))
        })
        .ok_or(AccountingError::Overflow)?;
    u64::try_from(total)
        .ok()
        .and_then(|fee| Zatoshis::new(fee).ok())
        .ok_or(AccountingError::NegativeFee(total))
}

#[cfg(test)]
mod tests {
    use zaino_primitives::types::{
        PqLock, PqOutput, Script, SproutData, TransactionId, TransparentInput, TransparentOutput,
        V7Data, ValuePoolDeltas,
    };

    use super::*;

    fn zats(value: u64) -> Zatoshis {
        Zatoshis::new(value).expect("in range")
    }

    fn legacy(value: u64) -> TransparentOutput {
        TransparentOutput {
            value: zats(value),
            script: Script::new(vec![0x51]),
        }
    }

    fn pq(value: u64) -> PqOutput {
        PqOutput {
            value: zats(value),
            lock: PqLock {
                format: 0,
                scheme: 1,
                commitment: [7; 32],
            },
        }
    }

    fn input() -> TransparentInput {
        TransparentInput {
            prev_txid: TransactionId::from([1; 32]),
            prev_index: 0,
        }
    }

    fn tx(transparent: TransparentData) -> Transaction {
        Transaction {
            txid: TransactionId::from([9; 32]),
            transparent,
            sprout: SproutData::default(),
            sapling: Default::default(),
            orchard: Default::default(),
            ironwood: Default::default(),
            v7: None,
        }
    }

    /// PQ outputs follow the legacy ones in the outpoint space.
    #[test]
    fn an_outpoint_names_a_coin_of_its_kind() {
        let transparent = TransparentData {
            outputs: vec![legacy(1), legacy(2)],
            pq_outputs: vec![pq(3)],
            ..TransparentData::default()
        };
        assert_eq!(
            coin(&transparent, 1),
            Some(TransparentCoin::Legacy(legacy(2)))
        );
        assert_eq!(coin(&transparent, 2), Some(TransparentCoin::Pq(pq(3))));
        assert_eq!(coin(&transparent, 3), None);
    }

    /// Both lists count on both sides; the implied fee is what is left, and
    /// outputs above inputs are refused.
    #[test]
    fn the_implicit_fee_is_inputs_less_outputs() {
        let spending = tx(TransparentData {
            inputs: vec![input()],
            outputs: vec![legacy(40)],
            pq_inputs: vec![input()],
            pq_outputs: vec![pq(50)],
        });
        let spent = [
            TransparentCoin::Legacy(legacy(60)),
            TransparentCoin::Pq(pq(45)),
        ];
        assert_eq!(
            transparent_delta(&spending, &spent).map(|delta| delta.as_i64()),
            Ok(15)
        );
        assert_eq!(fee(&spending, &spent), Ok(zats(15)));
        assert_eq!(
            fee(&spending, &spent[..1]),
            Err(AccountingError::SpentCoins {
                inputs: 2,
                coins: 1
            })
        );
        let poor = [
            TransparentCoin::Legacy(legacy(60)),
            TransparentCoin::Pq(pq(5)),
        ];
        assert_eq!(
            fee(&spending, &poor),
            Err(AccountingError::NegativeFee(-25))
        );
    }

    /// A v7 transaction states its fee; a positive fee delta is refused.
    #[test]
    fn the_explicit_fee_is_the_negated_fee_delta() {
        let v7 = |fee: i64| {
            let mut tx = tx(TransparentData::default());
            tx.v7 = Some(V7Data {
                deltas: ValuePoolDeltas {
                    fee: SignedZatoshis::try_new(fee).expect("in range"),
                    ..ValuePoolDeltas::default()
                },
                coinbase: None,
            });
            tx
        };
        assert_eq!(fee(&v7(-1000), &[]), Ok(zats(1000)));
        assert_eq!(fee(&v7(0), &[]), Ok(zats(0)));
        assert!(matches!(
            fee(&v7(5), &[]),
            Err(AccountingError::FeeDelta(_))
        ));
    }
}
