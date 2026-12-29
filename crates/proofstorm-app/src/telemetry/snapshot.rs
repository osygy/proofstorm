//! The newest reading of every component, and what moved between readings.
//! Sweeps read everything and quick reads a few components, in any order.
use super::{Reading, Readings, moves::Moves, retention};
use proofstorm_view::{CellUsage, Move, SystemView};
use std::collections::{BTreeMap, BTreeSet};

pub struct Snapshot {
    pub view: SystemView,
    moves: Moves,
    /// When each component's reading in `view` was finished, by cell
    /// incarnation and component.
    read_at: BTreeMap<(String, String), i64>,
}

impl Snapshot {
    pub(super) fn new(started_ms: i64) -> Self {
        Self {
            view: SystemView::default(),
            moves: Moves::new(started_ms),
            read_at: BTreeMap::new(),
        }
    }

    /// One cell's measured changes since `since_ms`, oldest first.
    #[must_use]
    pub fn moves(&self, instance_id: &str, since_ms: i64) -> Vec<Move> {
        self.view.cell(instance_id).map_or_else(Vec::new, |cell| {
            self.moves.since(&cell.incarnation, since_ms)
        })
    }

    /// Everything read again. `view` comes without balances.
    pub(super) fn sweep(&mut self, mut view: SystemView, mut readings: Readings) {
        for cell in &mut view.cells {
            if let Some(readings) = readings.remove(&cell.incarnation) {
                self.take(cell, readings);
            }
            cell.history = self.moves.history(&cell.incarnation);
        }
        retention::retain(&mut view, &self.view);
        self.view = view;
        // A failed sweep keeps the previous cells, so this keeps their history.
        let cells = &self.view.cells;
        let known = |incarnation: &str| cells.iter().any(|cell| cell.incarnation == incarnation);
        self.moves.keep_cells(known);
        self.read_at
            .retain(|(incarnation, _), _| known(incarnation));
    }

    /// A few components of one cell read again.
    pub(super) fn quick(&mut self, incarnation: &str, readings: Vec<Reading>) {
        let mut cells = self.view.cells.iter();
        let Some(at) = cells.position(|cell| cell.incarnation == incarnation) else {
            return;
        };
        let mut cell = self.view.cells[at].clone();
        self.take(&mut cell, readings);
        cell.history = self.moves.history(incarnation);
        for balance in &mut cell.balances {
            retention::keep_last(balance, &self.view.cells[at].balances, false);
        }
        self.view.cells[at] = cell;
    }

    /// Put readings of one cell in `cell`, and compare them with the last.
    fn take(&mut self, cell: &mut CellUsage, readings: Vec<Reading>) {
        let incarnation = &cell.incarnation;
        let mut newer = Vec::new();
        for reading in readings {
            let component = reading.balance.component.clone();
            let read_at = self
                .read_at
                .entry((incarnation.clone(), component.clone()))
                .or_insert(i64::MIN);
            // Two reads of one component can overlap. One that began before
            // the stored one ended may show an older state.
            let balance = if reading.started_ms >= *read_at {
                *read_at = reading.finished_ms;
                newer.push(reading.clone());
                Some(reading.balance)
            } else {
                self.view
                    .cells
                    .iter()
                    .find(|cell| cell.incarnation == *incarnation)
                    .and_then(|cell| cell.balances.iter().find(|b| b.component == component))
                    .cloned()
            };
            let Some(balance) = balance else { continue };
            match cell.balances.iter_mut().find(|b| b.component == component) {
                Some(old) => *old = balance,
                None => cell.balances.push(balance),
            }
        }
        let present = cell
            .balances
            .iter()
            .map(|balance| balance.component.clone())
            .collect::<BTreeSet<_>>();
        self.moves.observe(incarnation, &present, &newer);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proofstorm_view::ComponentBalance;

    fn height(started_ms: i64, finished_ms: i64, height: Option<u64>) -> Vec<Reading> {
        vec![Reading {
            started_ms,
            finished_ms,
            balance: ComponentBalance {
                rollout_digest: Some("v1".into()),
                component: "btc".into(),
                observed_at_unix: finished_ms / 1000,
                error: height.is_none().then(|| "failed".into()),
                block_height: height,
                ..ComponentBalance::default()
            },
        }]
    }
    fn view() -> SystemView {
        SystemView {
            cells: vec![CellUsage {
                incarnation: "workspace:key".into(),
                id: "cell".into(),
                ..CellUsage::default()
            }],
            ..SystemView::default()
        }
    }
    fn sweep(snapshot: &mut Snapshot, readings: Vec<Reading>) {
        snapshot.sweep(view(), Readings::from([("workspace:key".into(), readings)]));
    }
    fn shown(snapshot: &Snapshot) -> Option<u64> {
        snapshot.view.cells[0].balances[0].block_height
    }

    #[test]
    fn a_sweep_that_began_first_does_not_undo_a_quick_read() {
        let mut snapshot = Snapshot::new(0);
        sweep(&mut snapshot, height(1_000, 1_050, Some(7)));
        snapshot.quick("workspace:key", height(6_020, 6_060, Some(8)));
        // Read before the block arrived, handed over after it was seen.
        sweep(&mut snapshot, height(6_000, 6_400, Some(7)));
        assert_eq!(shown(&snapshot), Some(8));
        assert_eq!(snapshot.moves("cell", 0).len(), 1);
        sweep(&mut snapshot, height(11_000, 11_050, Some(8)));
        assert_eq!(shown(&snapshot), Some(8));
        assert_eq!(snapshot.moves("cell", 0).len(), 1);
        assert!(snapshot.moves("another", 0).is_empty());
    }

    #[test]
    fn an_unavailable_cluster_keeps_the_history_and_a_removed_cell_does_not() {
        let mut snapshot = Snapshot::new(0);
        sweep(&mut snapshot, height(1_000, 1_050, Some(7)));
        sweep(&mut snapshot, height(6_000, 6_050, Some(8)));
        let failed = SystemView {
            error: Some("unavailable".into()),
            ..SystemView::default()
        };
        snapshot.sweep(failed, Readings::new());
        assert_eq!(snapshot.moves("cell", 0).len(), 1);
        // What could be read since then shows.
        snapshot.quick("workspace:key", height(7_000, 7_050, Some(8)));
        assert_eq!(snapshot.view.cells[0].balances[0].observed_at_unix, 7);
        // Only good readings count: the next one compares with the last.
        sweep(&mut snapshot, height(16_000, 16_050, Some(9)));
        let last = snapshot.moves("cell", 0).pop().unwrap();
        assert_eq!((last.from_ms, last.at_ms), (7_050, 16_050));
        // The balances say which moves they include, and how far back they go.
        let history = &snapshot.view.cells[0].history;
        assert_eq!(history.last_move, last.id);
        assert_eq!(history.from_ms, BTreeMap::from([("btc".into(), 1_050)]));
        snapshot.sweep(SystemView::default(), Readings::new());
        assert!(snapshot.view.cells.is_empty() && snapshot.read_at.is_empty());
        sweep(&mut snapshot, height(26_000, 26_050, Some(20)));
        assert!(snapshot.moves("cell", 0).is_empty());
    }

    #[test]
    fn a_quick_read_of_an_unknown_cell_is_dropped() {
        let mut snapshot = Snapshot::new(0);
        snapshot.quick("workspace:key", height(1_000, 1_050, Some(7)));
        assert!(snapshot.view.cells.is_empty());
    }
}
