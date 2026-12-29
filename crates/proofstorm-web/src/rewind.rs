//! What a cell's components held at an earlier moment: today's readings with
//! the measured changes since then taken back out. What no change describes,
//! such as on-chain amounts and memory, is unknown and left out.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
use proofstorm_view::{
    BalanceAmount, CellUsage, ComponentBalance, HoldingsObservation, MintHolding, Move, MoveKind,
    ObservedChannel,
};

/// The readings as they were at `at_ms`. `moves` must hold every move between
/// that moment and the one `usage` was read at, in either direction.
pub fn rewind(usage: &CellUsage, moves: &[Move], at_ms: i64) -> CellUsage {
    let change = Changed {
        moves,
        at_ms,
        read: usage.history.last_move,
    };
    let balances = usage
        .balances
        .iter()
        // Before its first reading, a component's state is unknown.
        .filter(|balance| {
            let from = usage.history.from_ms.get(&balance.component);
            from.is_some_and(|from| *from <= at_ms)
        })
        .map(|balance| change.balance(balance))
        .collect();
    CellUsage {
        incarnation: usage.incarnation.clone(),
        id: usage.id.clone(),
        name: usage.name.clone(),
        balances,
        ..CellUsage::default()
    }
}

struct Changed<'a> {
    moves: &'a [Move],
    at_ms: i64,
    /// The newest move the readings include.
    read: i64,
}
impl Changed<'_> {
    /// Moves to take out of the readings (`-1`), or to add to them (`1`) when
    /// the moment is later than the readings.
    fn since(&self) -> impl Iterator<Item = (i128, &MoveKind)> {
        self.moves.iter().filter_map(|change| {
            let sign = match (change.id <= self.read, change.at_ms <= self.at_ms) {
                (true, false) => -1,
                (false, true) => 1,
                _ => return None,
            };
            Some((sign, &change.kind))
        })
    }

    fn balance(&self, now: &ComponentBalance) -> ComponentBalance {
        let at = self.at_ms / 1000;
        let mut then = ComponentBalance {
            error: None,
            amounts: Vec::new(),
            block_height: now.block_height.map(|height| self.height(now, height)),
            ..now.clone()
        };
        then.set_observed_at(at);
        if let Some(lightning) = &mut then.lightning {
            lightning.error = None;
            // A payment was in flight, so these balances aren't settled ones.
            lightning.channels.retain(|channel| !channel.pending);
            for channel in &mut lightning.channels {
                self.channel(&now.component, channel);
            }
            then.amounts = local(now, &lightning.channels);
        }
        if let Some(holdings) = &mut then.holdings {
            holdings.error = None;
            holdings.mints = self.holdings(now, holdings);
            let held = holdings.mints.iter().map(MintHolding::held_sat).sum();
            then.amounts = vec![amount("Held", held)];
        }
        then
    }

    fn height(&self, now: &ComponentBalance, height: u64) -> u64 {
        let blocks = self.moves.iter().filter_map(|change| match &change.kind {
            MoveKind::Block {
                component,
                before,
                height,
            } if *component == now.component => Some((change.at_ms, *before, *height)),
            _ => None,
        });
        // The newest block by then, or the height before the first one after.
        let (before, after): (Vec<_>, Vec<_>) = blocks.partition(|block| block.0 <= self.at_ms);
        before
            .last()
            .map(|block| block.2)
            .or_else(|| after.first().map(|block| block.1))
            .unwrap_or(height)
    }

    fn channel(&self, component: &str, channel: &mut ObservedChannel) {
        let shift = self
            .since()
            .filter_map(|(sign, kind)| match kind {
                MoveKind::Channel {
                    channel: id,
                    from,
                    to,
                    msat,
                } if id == channel.id() => {
                    let gained = i128::from(to == component) - i128::from(from == component);
                    Some(sign * gained * i128::from(*msat))
                }
                _ => None,
            })
            .sum::<i128>();
        channel.local_msat = moved(channel.local_msat, shift);
        channel.remote_msat = moved(channel.remote_msat, -shift);
    }

    fn holdings(&self, now: &ComponentBalance, read: &HoldingsObservation) -> Vec<MintHolding> {
        // Changes are known per mint of this cell, whichever URL it had.
        let mut held = read
            .by_mint()
            .into_iter()
            .map(|(mint, sat)| (mint, i128::from(sat)))
            .collect::<std::collections::BTreeMap<_, _>>();
        for (sign, kind) in self.since() {
            if let MoveKind::Ecash {
                wallet,
                mint,
                sat,
                gained,
            } = kind
                && *wallet == now.component
            {
                let gained = if *gained { 1 } else { -1 };
                *held.entry(mint).or_default() += sign * gained * i128::from(*sat);
            }
        }
        held.into_iter()
            .map(|(mint, sat)| MintHolding {
                id: mint.into(),
                mint: Some(mint.into()),
                amounts: vec![amount("Held", moved(0, sat))],
            })
            .collect()
    }
}

/// What the node could send. Unknown while one of its channels is.
fn local(now: &ComponentBalance, then: &[ObservedChannel]) -> Vec<BalanceAmount> {
    let channels = now.lightning.as_ref().map_or(&[][..], |l| &l.channels);
    if channels.len() != then.len() {
        return Vec::new();
    }
    let total = |channels: &[ObservedChannel]| {
        channels
            .iter()
            .map(|c| i128::from(c.local_msat / 1000))
            .sum::<i128>()
    };
    now.amounts
        .iter()
        .filter(|a| a.label == "Local" || a.label == "Lightning")
        .map(|a| amount(&a.label, moved(a.sat, total(then) - total(channels))))
        .collect()
}
fn amount(label: &str, sat: u64) -> BalanceAmount {
    BalanceAmount {
        label: label.into(),
        sat,
    }
}
fn moved(value: u64, by: i128) -> u64 {
    u64::try_from((i128::from(value) + by).max(0)).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proofstorm_view::{History, LightningObservation};
    use std::collections::BTreeMap;

    fn change(id: i64, at_ms: i64, kind: MoveKind) -> Move {
        Move {
            id,
            from_ms: at_ms - 1_000,
            at_ms,
            kind,
        }
    }
    fn paid(from: &str, to: &str, sat: u64) -> MoveKind {
        MoveKind::Channel {
            channel: "tx:0".into(),
            from: from.into(),
            to: to.into(),
            msat: sat * 1_000,
        }
    }
    fn ecash(sat: u64, gained: bool) -> MoveKind {
        MoveKind::Ecash {
            wallet: "ann".into(),
            mint: "mint".into(),
            sat,
            gained,
        }
    }
    fn mined(before: u64, height: u64) -> MoveKind {
        MoveKind::Block {
            component: "btc".into(),
            before,
            height,
        }
    }
    fn empty(component: &str) -> ComponentBalance {
        ComponentBalance {
            component: component.into(),
            observed_at_unix: 100,
            ..ComponentBalance::default()
        }
    }
    /// Everything read at 100 s, with move 4 as the newest one included.
    fn usage() -> CellUsage {
        let node = |name: &str, local: u64| ComponentBalance {
            lightning: Some(LightningObservation {
                observed_at_unix: 100,
                channels: vec![ObservedChannel {
                    funding_outpoint: "tx:0".into(),
                    active: true,
                    capacity_msat: 1_000_000,
                    local_msat: local * 1_000,
                    remote_msat: 1_000_000 - local * 1_000,
                    ..ObservedChannel::default()
                }],
                ..LightningObservation::default()
            }),
            amounts: vec![amount("On-chain", 5), amount("Local", local)],
            ..empty(name)
        };
        CellUsage {
            history: History {
                last_move: 4,
                from_ms: ["btc", "lnd", "cln", "ann"]
                    .map(|id| (id.to_owned(), 50_000))
                    .into(),
            },
            balances: vec![
                ComponentBalance {
                    block_height: Some(12),
                    ..empty("btc")
                },
                node("lnd", 300),
                node("cln", 700),
                ComponentBalance {
                    holdings: Some(HoldingsObservation {
                        observed_at_unix: 100,
                        error: None,
                        mints: vec![MintHolding {
                            id: "x".into(),
                            mint: Some("mint".into()),
                            amounts: vec![amount("Spendable", 40), amount("Pending spent", 9)],
                        }],
                    }),
                    ..empty("ann")
                },
            ],
            ..CellUsage::default()
        }
    }
    fn moves() -> Vec<Move> {
        vec![
            change(1, 60_000, mined(10, 11)),
            change(2, 70_000, paid("lnd", "cln", 200)),
            change(3, 80_000, ecash(100, true)),
            change(4, 90_000, ecash(60, false)),
            // Newer than the readings.
            change(5, 101_000, paid("cln", "lnd", 50)),
            change(6, 102_000, mined(12, 13)),
        ]
    }
    /// Every component's first amount, or its block height.
    fn at(ms: i64) -> BTreeMap<String, u64> {
        rewind(&usage(), &moves(), ms)
            .balances
            .into_iter()
            .filter_map(|b| {
                let value = b.block_height.or(b.amounts.first().map(|a| a.sat))?;
                Some((b.component, value))
            })
            .collect()
    }
    fn values(btc: u64, lnd: u64, cln: u64, ann: u64) -> BTreeMap<String, u64> {
        [("btc", btc), ("lnd", lnd), ("cln", cln), ("ann", ann)]
            .map(|(id, value)| (id.to_owned(), value))
            .into()
    }

    #[test]
    fn balances_go_back_and_forth_with_the_moves() {
        assert_eq!(at(55_000), values(10, 500, 500, 0));
        assert_eq!(at(65_000), values(11, 500, 500, 0));
        assert_eq!(at(75_000), values(11, 300, 700, 0));
        assert_eq!(at(85_000), values(11, 300, 700, 100));
        assert_eq!(at(95_000), values(11, 300, 700, 40));
        // Later than the readings, as when a replay plays on.
        assert_eq!(at(101_500), values(11, 350, 650, 40));
        assert_eq!(at(103_000), values(13, 350, 650, 40));
    }

    #[test]
    fn what_was_never_measured_stays_unknown() {
        assert!(at(49_999).is_empty());
        let labels = |usage: &CellUsage| {
            usage
                .balances
                .iter()
                .flat_map(|b| b.amounts.iter().map(|a| a.label.clone()))
                .collect::<Vec<_>>()
        };
        let then = rewind(&usage(), &moves(), 75_000);
        assert_eq!(labels(&then), ["Local", "Local", "Held"]);
        // Mid-payment, a node's balance is neither the old nor the new one.
        let mut paying = usage();
        paying.balances[1].lightning.as_mut().unwrap().channels[0].pending = true;
        let then = rewind(&paying, &moves(), 75_000);
        assert_eq!(labels(&then), ["Local", "Held"]);
    }
}
