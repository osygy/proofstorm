//! What changed between one reading of a component and the next. A move states
//! only what two good readings show, never what caused it.
use super::Reading;
use proofstorm_view::{ComponentBalance, History, LIVE_SECONDS, Move, MoveKind, ObservedChannel};
use std::{
    cmp::Ordering::{Equal, Greater, Less},
    collections::{BTreeMap, BTreeSet},
};

/// Every cell's recent moves, by cell incarnation, in memory only.
pub(super) struct Moves {
    cells: BTreeMap<String, CellMoves>,
    next_id: i64,
}

#[derive(Default)]
struct CellMoves {
    components: BTreeMap<String, Component>,
    channels: BTreeMap<String, Settled>,
    last_move: i64,
    moves: Vec<Move>,
}

/// What a component's next reading is compared with.
#[derive(Default)]
struct Component {
    /// Its configuration when it was last read.
    rollout: Option<String>,
    /// When it was first read, as configured now.
    first_ms: Option<i64>,
    height: Option<(i64, u64)>,
    ecash: Option<Held>,
    /// Its Lightning node's key.
    node: Option<String>,
    /// Its last channel reading failed.
    channels_failed: bool,
}

/// A channel's last settled balances, as one of its two ends reported them.
struct Settled {
    reader: String,
    /// The reader reports balances, not what it could send or receive.
    exact: bool,
    at_ms: i64,
    local_msat: u64,
    remote_msat: u64,
}

struct Held {
    at_ms: i64,
    mints: BTreeMap<String, u64>,
}

impl Moves {
    /// Counting from the start time keeps IDs rising across restarts.
    pub(super) fn new(started_ms: i64) -> Self {
        Self {
            cells: BTreeMap::new(),
            next_id: started_ms,
        }
    }

    pub(super) fn since(&self, incarnation: &str, since_ms: i64) -> Vec<Move> {
        self.cells.get(incarnation).map_or_else(Vec::new, |cell| {
            cell.moves
                .iter()
                .filter(|change| change.at_ms >= since_ms)
                .cloned()
                .collect()
        })
    }

    /// How the newest readings of one cell fit in with its moves.
    pub(super) fn history(&self, incarnation: &str) -> History {
        self.cells
            .get(incarnation)
            .map_or_else(History::default, |cell| History {
                last_move: cell.last_move,
                from_ms: cell
                    .components
                    .iter()
                    .filter_map(|(id, component)| Some((id.clone(), component.first_ms?)))
                    .collect(),
            })
    }

    pub(super) fn keep_cells(&mut self, keep: impl Fn(&str) -> bool) {
        self.cells.retain(|incarnation, _| keep(incarnation));
    }

    /// Compare new readings with the ones before. `present` names every
    /// component the cell has now, read this time or not.
    pub(super) fn observe(
        &mut self,
        incarnation: &str,
        present: &BTreeSet<String>,
        readings: &[Reading],
    ) {
        let cell = self.cells.entry(incarnation.to_owned()).or_default();
        let mut readings = readings.iter().collect::<Vec<_>>();
        readings.sort_by_key(|reading| &reading.balance.component);
        cell.forget_replaced(present, &readings);
        let mut found = Vec::new();
        for reading in &readings {
            let id = &reading.balance.component;
            let component = cell.components.entry(id.clone()).or_default();
            if reading.balance.error.is_none() {
                component.first_ms.get_or_insert(reading.finished_ms);
            }
            component.block(reading, &mut found);
            component.ecash(reading, &mut found);
            component.node(&reading.balance);
        }
        for reading in &readings {
            cell.channels(reading, &mut found);
        }
        for (from_ms, at_ms, kind) in found {
            self.next_id += 1;
            cell.last_move = self.next_id;
            cell.moves.push(Move {
                id: self.next_id,
                from_ms,
                at_ms,
                kind,
            });
        }
        if let Some(newest) = readings.iter().map(|reading| reading.finished_ms).max() {
            cell.moves
                .retain(|change| change.at_ms >= newest - LIVE_SECONDS * 1000);
        }
    }
}

/// When the reading before was taken, when the new one was, and what changed.
type Found = Vec<(i64, i64, MoveKind)>;

impl CellMoves {
    /// A removed or reconfigured component starts over: its next reading has
    /// nothing to be compared with.
    fn forget_replaced(&mut self, present: &BTreeSet<String>, readings: &[&Reading]) {
        self.components.retain(|id, _| present.contains(id));
        for reading in readings {
            let rollout = &reading.balance.rollout_digest;
            let component = self
                .components
                .entry(reading.balance.component.clone())
                .or_default();
            if component.rollout != *rollout {
                *component = Component {
                    rollout: rollout.clone(),
                    ..Component::default()
                };
                let id = &reading.balance.component;
                self.channels.retain(|_, channel| channel.reader != *id);
            }
        }
        self.channels
            .retain(|_, channel| present.contains(&channel.reader));
    }

    fn channels(&mut self, reading: &Reading, found: &mut Found) {
        let component = &reading.balance.component;
        let Some(lightning) = reading
            .balance
            .lightning
            .as_ref()
            .filter(|lightning| lightning.error.is_none())
        else {
            return;
        };
        self.channels.retain(|id, settled| {
            settled.reader != *component
                || lightning.channels.iter().any(|channel| channel.id() == id)
        });
        for channel in &lightning.channels {
            // Mid-payment, one side has paid and the other hasn't been. Wait.
            if channel.pending {
                continue;
            }
            let now = Settled {
                reader: component.clone(),
                exact: !channel.capacity_only,
                at_ms: reading.finished_ms,
                local_msat: channel.local_msat,
                remote_msat: channel.remote_msat,
            };
            if let Some(last) = self.channels.get(channel.id()) {
                if last.reader == *component {
                    match shift(last, &now) {
                        Shift::Unfinished => continue,
                        Shift::None => {}
                        Shift::Paid { sent, msat } => {
                            if let Some(kind) = self.payment(component, channel, sent, msat) {
                                found.push((last.at_ms, now.at_ms, kind));
                            }
                        }
                    }
                } else {
                    // The two ends report at slightly different times. Stick
                    // with one, unless it fails or the other is more exact.
                    let better = now.exact && !last.exact;
                    let failed = |c: &Component| c.channels_failed;
                    if !better && !self.components.get(&last.reader).is_some_and(failed) {
                        continue;
                    }
                }
            }
            self.channels.insert(channel.id().to_owned(), now);
        }
    }

    /// The move for a payment `component` sent or received, when the other
    /// node belongs to the cell. Two components with one key could both be it.
    fn payment(
        &self,
        component: &str,
        channel: &ObservedChannel,
        sent: bool,
        msat: u64,
    ) -> Option<MoveKind> {
        let mut peers = self
            .components
            .iter()
            .filter(|(_, c)| c.node.as_ref() == Some(&channel.peer_pubkey));
        let (Some((peer, _)), None) = (peers.next(), peers.next()) else {
            return None;
        };
        let (here, peer) = (component.to_owned(), peer.clone());
        let (from, to) = if sent { (here, peer) } else { (peer, here) };
        Some(MoveKind::Channel {
            channel: channel.id().to_owned(),
            from,
            to,
            msat,
        })
    }
}

impl Component {
    fn block(&mut self, reading: &Reading, found: &mut Found) {
        let component = &reading.balance.component;
        let Some(height) = reading.balance.block_height else {
            return;
        };
        let last = self.height.replace((reading.finished_ms, height));
        if let Some((from_ms, before)) = last
            && height > before
        {
            found.push((
                from_ms,
                reading.finished_ms,
                MoveKind::Block {
                    component: component.clone(),
                    before,
                    height,
                },
            ));
        }
    }

    fn ecash(&mut self, reading: &Reading, found: &mut Found) {
        let wallet = &reading.balance.component;
        let Some(holdings) = reading
            .balance
            .holdings
            .as_ref()
            .filter(|holdings| holdings.error.is_none())
        else {
            return;
        };
        // Ecash from a mint outside the cell has no other end to show.
        let mints = holdings.by_mint().into_iter();
        let now = Held {
            at_ms: reading.finished_ms,
            mints: mints.map(|(mint, sat)| (mint.to_owned(), sat)).collect(),
        };
        if let Some(last) = &self.ecash {
            for mint in last
                .mints
                .keys()
                .chain(now.mints.keys())
                .collect::<BTreeSet<_>>()
            {
                let amount = |held: &Held| held.mints.get(mint).copied().unwrap_or(0);
                let (before, after) = (amount(last), amount(&now));
                if before != after {
                    found.push((
                        last.at_ms,
                        now.at_ms,
                        MoveKind::Ecash {
                            wallet: wallet.clone(),
                            mint: mint.clone(),
                            sat: before.abs_diff(after),
                            gained: after > before,
                        },
                    ));
                }
            }
        }
        self.ecash = Some(now);
    }

    /// Remember the node's key, and whether its channels could be read.
    fn node(&mut self, balance: &ComponentBalance) {
        let Some(lightning) = &balance.lightning else {
            return;
        };
        self.channels_failed = lightning.error.is_some();
        if !self.channels_failed && lightning.node_pubkey.is_some() {
            self.node.clone_from(&lightning.node_pubkey);
        }
    }
}

enum Shift {
    None,
    /// What the receiving side gained. The payer can lose more: it may also
    /// pay the channel's own transaction fee.
    Paid {
        sent: bool,
        msat: u64,
    },
    /// Only one side has moved, from a node that doesn't report payments in
    /// flight. The other side may follow.
    Unfinished,
}

fn shift(last: &Settled, now: &Settled) -> Shift {
    match (
        now.local_msat.cmp(&last.local_msat),
        now.remote_msat.cmp(&last.remote_msat),
    ) {
        (Less, Greater) => Shift::Paid {
            sent: true,
            msat: now.remote_msat - last.remote_msat,
        },
        (Greater, Less) => Shift::Paid {
            sent: false,
            msat: now.local_msat - last.local_msat,
        },
        (Less | Greater, Equal) | (Equal, Less | Greater) if !now.exact => Shift::Unfinished,
        _ => Shift::None,
    }
}

#[cfg(test)]
#[path = "moves_tests.rs"]
mod tests;
