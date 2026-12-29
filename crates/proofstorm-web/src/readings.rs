//! The one value each card shows, and whether it can still be trusted.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
use crate::model::{OBSERVATION_MAX_AGE, sat};
use proofstorm_core::ComponentKind;
use proofstorm_view::{CellUsage, ComponentBalance, HoldingsObservation, MintHolding, UsageTotals};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reading {
    pub value: String,
    pub label: String,
    /// The value is old, or a component that was readable no longer is.
    pub stale: bool,
}
impl Default for Reading {
    fn default() -> Self {
        Self::new(None, "Balance")
    }
}
impl Reading {
    fn new(value: Option<String>, label: &str) -> Self {
        Self {
            value: value.unwrap_or_else(|| "—".into()),
            label: label.into(),
            stale: false,
        }
    }
    /// Say so when the value was read a while ago.
    fn read_at(mut self, unix: i64, now: i64) -> Self {
        let seconds = now.saturating_sub(unix);
        if unix > 0 && seconds > OBSERVATION_MAX_AGE {
            self.label = format!("{} old", crate::live::age(seconds));
            self.stale = true;
        }
        self
    }
}

/// The reading of every component, by ID.
pub fn readings<'a>(
    components: impl IntoIterator<Item = (&'a str, ComponentKind)>,
    usage: Option<&CellUsage>,
    now: i64,
) -> BTreeMap<String, Reading> {
    components
        .into_iter()
        .map(|(id, kind)| {
            let own = |label| {
                let balance = usage.and_then(|u| u.balances.iter().find(|b| b.component == id));
                balance.map_or_else(|| Reading::new(None, label), |b| own(b, kind, now))
            };
            let reading = match kind {
                ComponentKind::Bitcoin => own("Block height"),
                ComponentKind::Lightning | ComponentKind::Wallet => own("Balance"),
                ComponentKind::Mint => usage
                    .and_then(|usage| held_at(usage, id, now))
                    .unwrap_or_else(|| Reading::new(None, HELD)),
                _ => Reading::new(memory(usage, id), "Memory"),
            };
            (id.to_owned(), reading)
        })
        .collect()
}

pub const HELD: &str = "Held by cell wallets";

fn own(balance: &ComponentBalance, kind: ComponentKind, now: i64) -> Reading {
    if balance.error.is_some() {
        // A wallet nobody has used yet can't be read either. That is not news.
        let known = [
            balance.bitcoin.as_ref().map(|o| o.observed_at_unix),
            balance.lightning.as_ref().map(|o| o.observed_at_unix),
            balance.holdings.as_ref().map(|o| o.observed_at_unix),
        ]
        .into_iter()
        .flatten()
        .any(|at| at > 0);
        return Reading {
            stale: known,
            ..Reading::new(None, if known { "Not readable" } else { "No reading" })
        };
    }
    let reading = if kind == ComponentKind::Bitcoin {
        Reading::new(balance.block_height.map(sat), "Block height")
    } else {
        let amount = balance
            .amounts
            .iter()
            .find(|a| a.label == "Spendable" || a.label == "Local")
            .or_else(|| balance.amounts.first());
        Reading::new(
            amount.map(|a| format!("{} sat", sat(a.sat))),
            amount.map_or("Balance", |a| &a.label),
        )
    };
    reading.read_at(balance.observed_at_unix, now)
}

/// The ecash from `mint` in this cell's wallets. Other holders are unknown.
fn held_at(usage: &CellUsage, mint: &str, now: i64) -> Option<Reading> {
    let read = usage
        .balances
        .iter()
        .filter_map(|balance| balance.holdings.as_ref())
        .filter(|holdings| holdings.observed_at_unix > 0)
        .collect::<Vec<_>>();
    let here = |holdings: &&&HoldingsObservation| {
        holdings
            .mints
            .iter()
            .any(|h| h.mint.as_deref() == Some(mint))
    };
    // The total is as old as its oldest part.
    let oldest = read
        .iter()
        .filter(here)
        .map(|holdings| holdings.observed_at_unix)
        .min()
        .or_else(|| read.iter().map(|holdings| holdings.observed_at_unix).max())?;
    let held = read
        .iter()
        .flat_map(|holdings| &holdings.mints)
        .filter(|holding| holding.mint.as_deref() == Some(mint))
        .map(MintHolding::held_sat)
        .fold(0, u64::saturating_add);
    Some(Reading::new(Some(format!("{} sat", sat(held))), HELD).read_at(oldest, now))
}
/// The memory a component's containers use.
pub fn memory(usage: Option<&CellUsage>, component: &str) -> Option<String> {
    let mut processes = usage?
        .processes
        .iter()
        .filter(|process| process.component.as_deref() == Some(component))
        .peekable();
    processes.peek()?;
    UsageTotals::from_processes(processes)
        .memory_bytes
        .map(|bytes| crate::model::memory(Some(bytes)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proofstorm_view::BalanceAmount;

    fn wallet(id: &str, at: i64, held: &[(&str, &str, u64)]) -> ComponentBalance {
        let mut mints = BTreeMap::<&str, Vec<BalanceAmount>>::new();
        for (mint, label, sat) in held {
            mints.entry(mint).or_default().push(BalanceAmount {
                label: (*label).into(),
                sat: *sat,
            });
        }
        let mints = mints
            .into_iter()
            .map(|(mint, amounts)| MintHolding {
                id: mint.into(),
                mint: Some(mint.into()),
                amounts,
            })
            .collect::<Vec<_>>();
        ComponentBalance {
            component: id.into(),
            observed_at_unix: at,
            amounts: mints.iter().flat_map(|m| m.amounts.clone()).collect(),
            holdings: Some(HoldingsObservation {
                observed_at_unix: at,
                error: None,
                mints,
            }),
            ..ComponentBalance::default()
        }
    }
    fn read(balances: Vec<ComponentBalance>, now: i64) -> BTreeMap<String, Reading> {
        let usage = CellUsage {
            balances,
            ..CellUsage::default()
        };
        let components = [
            ("ann", ComponentKind::Wallet),
            ("ben", ComponentKind::Wallet),
            ("mint", ComponentKind::Mint),
            ("other", ComponentKind::Mint),
            ("database", ComponentKind::Database),
        ];
        readings(components, Some(&usage), now)
    }

    #[test]
    fn a_mint_shows_what_the_cells_wallets_hold() {
        let ann = [
            ("mint", "Spendable", 4000),
            ("mint", "Pending", 500),
            ("mint", "Pending spent", 70),
        ];
        let ben = [("mint", "Spendable", 99), ("other", "Spendable", 5)];
        let seen = read(vec![wallet("ann", 100, &ann), wallet("ben", 90, &ben)], 105);
        assert_eq!(seen["mint"].value, "4,599 sat");
        assert_eq!(seen["other"].value, "5 sat");
        assert_eq!(seen["ann"].value, "4,000 sat");
        assert_eq!(seen["database"].label, "Memory");
        assert!(seen.values().all(|reading| !reading.stale));
        // Only the wallet that is part of the total makes it old.
        let seen = read(vec![wallet("ann", 100, &ann), wallet("ben", 90, &ben)], 115);
        assert_eq!(seen["mint"].label, "25s old");
        assert!(seen["mint"].stale && !seen["ann"].stale);
        assert_eq!(read(vec![], 105)["mint"].value, "—");
        assert_eq!(
            read(vec![wallet("ann", 100, &[])], 105)["mint"].value,
            "0 sat"
        );
    }

    #[test]
    fn a_lost_reading_is_stale_but_a_wallet_never_used_is_not() {
        let mut lost = wallet("ann", 100, &[("mint", "Spendable", 7)]);
        lost.observed_at_unix = 105;
        lost.error = Some("failed".into());
        lost.amounts.clear();
        lost.holdings.as_mut().unwrap().error = Some("failed".into());
        let mut unused = wallet("ben", 105, &[]);
        unused.error = Some("failed".into());
        unused.holdings = Some(HoldingsObservation {
            error: Some("failed".into()),
            ..HoldingsObservation::default()
        });
        let seen = read(vec![lost, unused], 106);
        assert_eq!((seen["ann"].value.as_str(), seen["ann"].stale), ("—", true));
        assert_eq!(
            (seen["ben"].value.as_str(), seen["ben"].stale),
            ("—", false)
        );
        // What the lost wallet last held still counts.
        assert_eq!(seen["mint"].value, "7 sat");
    }
}
