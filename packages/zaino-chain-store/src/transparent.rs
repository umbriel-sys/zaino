//! Transparent address history, as the finalised range can report it.
//!
//! These are the port and effect types of
//! [`TransparentHistoryIndex`](crate::TransparentHistoryIndex). The module is
//! shaped to mirror `zaino_chain_head::transparent`, so a consumer merging the
//! two halves meets one shape rather than two.
//!
//! The store contributes the *effects* it can see below the finalised
//! watermark. It never constructs a complete history: an address's full
//! record is the store's contribution merged with the recent window's, and
//! neither half alone is an answer.

use zaino_primitives::types::{
    BlockTxPosition, CoinKey, Height, Outpoint, SignedZatoshis, TransactionId, TransparentCoin,
    Zatoshis, ZatoshisFlowSum,
};

/// What to report on, and over what range.
///
/// The range is not optional. The store answers for heights it holds and the
/// recent window answers for the rest; an unbounded query would overlap
/// whatever it is merged with and double-count the overlap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransparentHistoryQuery {
    /// The addresses and PQ keys to report on, as the store keys them.
    pub addresses: Vec<CoinKey>,
    /// Lowest height to include.
    pub start: Height,
    /// Highest height to include.
    pub end: Height,
    /// Most rows (receives and spends together) to read: past it the read
    /// is refused, [`ChainStoreError::TooManyRows`](crate::ChainStoreError::TooManyRows),
    /// before more is held.
    pub limit: usize,
}

/// An output the store holds, and where it was created.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocatedOutput {
    /// The queried address it pays.
    pub address: CoinKey,
    /// The outpoint that names it.
    pub outpoint: Outpoint,
    /// The output itself: value and script.
    pub output: TransparentCoin,
    /// Where the transaction creating it sits.
    pub position: BlockTxPosition,
    /// That transaction's identifier.
    pub txid: TransactionId,
}

/// An output the store has seen spent, and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocatedSpend {
    /// The queried address whose output was spent.
    pub address: CoinKey,
    /// The outpoint that was spent.
    pub outpoint: Outpoint,
    /// What it held, so a consumer can account for the value without a second
    /// lookup.
    pub value: Zatoshis,
    /// Where the spending transaction sits.
    pub position: BlockTxPosition,
    /// That transaction's identifier.
    pub txid: TransactionId,
    /// The spending input's position in its list: the legacy inputs for an
    /// address, the PQ inputs for a PQ key.
    pub input_index: u32,
}

/// What the finalised range shows happening to a set of addresses.
///
/// Outputs and spends, kept apart rather than netted into a balance.
/// Deliberately not a balance or a delta: those are whole-chain answers, and
/// this is a contribution to one. A net figure also cannot be merged — a
/// consumer reconciling a spend whose output lies on the other side of the
/// seam needs the individual effects, not their sum.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct StoreAddressEffects {
    /// Outputs created within the queried range.
    pub outputs: Vec<LocatedOutput>,
    /// Spends the store observed within the queried range.
    ///
    /// Includes spends of outputs created outside the range: the store knows
    /// the output because it holds the whole finalised chain, not just the
    /// queried window.
    pub spends: Vec<LocatedSpend>,
}

impl StoreAddressEffects {
    /// The net value change these effects describe, or `None` if it is not a
    /// representable signed value.
    ///
    /// A convenience for a consumer that has already merged both halves and
    /// wants a figure. Meaningless on one half alone, which is why it is a
    /// method here rather than a field: a field would invite reading it off an
    /// unmerged contribution.
    ///
    /// # What is bounded and what is not
    ///
    /// The gross sides — total received and total spent — are *flow*, not a
    /// balance: every output paying the address and every input spending its
    /// prior outputs across the range is counted, and the same coins can move
    /// through the address many times. Gross flow is therefore not bounded by
    /// the money supply, so each side accumulates into a [`ZatoshisFlowSum`],
    /// which is bounded only by machine representability and fails loud only on
    /// that overflow — unreachable here, where each element is a supply-bounded
    /// [`Zatoshis`] and the count is a `Vec`
    /// length.
    ///
    /// The *net* — received minus spent — is the change in the addresses'
    /// aggregate balance over the range. An aggregate balance lives in
    /// `[0, supply]`, so its change lives in `[-supply, +supply]`. That is the
    /// real invariant, and [`ZatoshisFlowSum::net`] enforces it as it lands
    /// the difference in a [`SignedZatoshis`]: a net whose magnitude exceeds the
    /// supply is not a representable signed value and yields `None` rather than a
    /// truncated figure.
    pub fn net_value(&self) -> Option<SignedZatoshis> {
        let received = ZatoshisFlowSum::try_accumulate(
            self.outputs.iter().map(|output| output.output.value()),
        )?;
        let spent = ZatoshisFlowSum::try_accumulate(self.spends.iter().map(|spend| spend.value))?;

        received.net(spent)
    }

    /// Whether the store observed nothing at all.
    pub fn is_empty(&self) -> bool {
        self.outputs.is_empty() && self.spends.is_empty()
    }
}

/// Part of one address's effects: whole blocks from the start asked about.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AddressPage {
    /// What happened in the page's blocks.
    pub effects: StoreAddressEffects,
    /// The height the next page starts at; `None` where this is the last.
    pub next: Option<Height>,
}

/// What one address received and spent over whole blocks from the start asked
/// about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AddressFlow {
    /// Every output paying it.
    pub received: ZatoshisFlowSum,
    /// Every output of it spent.
    pub spent: ZatoshisFlowSum,
    /// The height the next page starts at; `None` where this is the last.
    pub next: Option<Height>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use zaino_primitives::types::{Script, ScriptType, TransparentAddressKey, TransparentOutput};

    /// The largest amount the protocol allows, so two of them on one side
    /// exceed the supply magnitude a net delta may hold.
    const MAX: u64 = Zatoshis::MAX.as_u64();

    fn amount(value: u64) -> Zatoshis {
        Zatoshis::new(value).expect("a valid amount")
    }

    fn address() -> CoinKey {
        CoinKey::Legacy(TransparentAddressKey {
            hash: [0u8; 20],
            script_type: ScriptType::P2PKH,
        })
    }

    fn position() -> BlockTxPosition {
        BlockTxPosition {
            height: Height::try_from(1u32).expect("a valid height"),
            tx_index: 0,
        }
    }

    fn outpoint() -> Outpoint {
        Outpoint {
            txid: TransactionId::from([0u8; 32]),
            index: 0,
        }
    }

    fn effects(outputs: &[u64], spends: &[u64]) -> StoreAddressEffects {
        StoreAddressEffects {
            outputs: outputs
                .iter()
                .map(|value| LocatedOutput {
                    address: address(),
                    outpoint: outpoint(),
                    output: TransparentCoin::Legacy(TransparentOutput {
                        value: amount(*value),
                        script: Script::from(Vec::new()),
                    }),
                    position: position(),
                    txid: TransactionId::from([0u8; 32]),
                })
                .collect(),
            spends: spends
                .iter()
                .map(|value| LocatedSpend {
                    address: address(),
                    outpoint: outpoint(),
                    value: amount(*value),
                    position: position(),
                    txid: TransactionId::from([0u8; 32]),
                    input_index: 0,
                })
                .collect(),
        }
    }

    /// Receiving more than was spent is a positive delta.
    #[test]
    fn more_received_than_spent_is_a_receive() {
        let net = effects(&[100, 50], &[30])
            .net_value()
            .expect("well within the supply");

        assert_eq!(i64::from(net), 120);
        assert!(net.is_receive());
    }

    /// Spending more than was received is a negative delta.
    ///
    /// Legitimate on one half alone: the store sees spends of outputs created
    /// outside the queried range, so its contribution can be net negative.
    #[test]
    fn more_spent_than_received_is_a_spend() {
        let net = effects(&[10], &[70])
            .net_value()
            .expect("well within the supply");

        assert_eq!(i64::from(net), -60);
        assert!(net.is_spend());
    }

    /// Nothing observed is a zero delta, not an absent one.
    #[test]
    fn no_effects_net_to_zero() {
        assert_eq!(
            StoreAddressEffects::default().net_value(),
            Some(SignedZatoshis::try_new(0).expect("zero is in range"))
        );
    }

    /// Gross flow past the money supply is a legitimate answer, not corruption.
    ///
    /// `outputs`/`spends` are cumulative movements, so the same coins can pass
    /// through an address enough times to sum past the supply on either side.
    /// Here each gross side is twice the supply, yet they net to a
    /// within-supply delta, which is reported rather than refused.
    #[test]
    fn gross_flow_past_the_supply_is_allowed() {
        let net = effects(&[MAX, MAX], &[MAX])
            .net_value()
            .expect("gross flow is not supply-bounded");

        assert_eq!(
            i64::from(net),
            i64::try_from(MAX).expect("the supply fits in an i64")
        );
    }

    /// A net whose magnitude exceeds the supply is refused rather than wrapped.
    ///
    /// The net is a change in aggregate balance, which lives in
    /// `[-supply, +supply]`. A received/spent pairing that lands outside it is
    /// not a representable signed value, so it fails loud instead of saturating to a
    /// plausible figure.
    #[test]
    fn a_net_past_the_supply_is_refused() {
        assert_eq!(effects(&[MAX, MAX], &[]).net_value(), None);
        assert_eq!(effects(&[], &[MAX, MAX]).net_value(), None);
    }

    /// A net at exactly the supply is still an answer.
    ///
    /// The bound is inclusive, so the largest representable signed value is not
    /// mistaken for corruption.
    #[test]
    fn a_net_at_the_supply_is_allowed() {
        let net = effects(&[MAX], &[])
            .net_value()
            .expect("exactly the maximum");

        assert_eq!(
            i64::from(net),
            i64::try_from(MAX).expect("the supply fits in an i64")
        );
    }
}
