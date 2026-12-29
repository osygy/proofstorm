//! The moment of the open cell that is on screen: now, a frozen one, or up to
//! ten minutes ago. Everything the cell view draws goes through here.
use crate::{
    canvas_model::{self, CanvasNode},
    layout::Focus,
    live::{self, CardAction, Change, Feed, SHORTEST_MS},
    relationships::{self, Edge},
};
use leptos::prelude::*;
use proofstorm_view::{EnvironmentCell, Move, SystemView};
use std::{collections::BTreeMap, time::Duration};

/// How long a change stays on screen, a little longer than its animation.
const SHOWN: Duration = Duration::from_millis(4_200);
/// After a longer gap between two ticks, as in a background tab, a replay
/// skips the changes in it instead of showing them all at once.
const LONGEST_TICK_MS: i64 = 5_000;

#[derive(Clone, Copy)]
pub struct Watch {
    /// The view stands still. The cell doesn't.
    pub paused: RwSignal<bool>,
    /// The view plays an earlier moment.
    pub replaying: RwSignal<bool>,
    /// The moment on screen, on the server's clock. Moves on once a second.
    pub time: RwSignal<i64>,
    pub feed: RwSignal<Feed>,
    pub actions: Memo<BTreeMap<String, CardAction>>,
    pub effects: RwSignal<Vec<Change>>,
    clock: RwSignal<i64>,
    /// When `time` last moved on, on this browser's clock.
    ticked: StoredValue<i64>,
}

// Whole milliseconds since 1970 are exact in an f64.
#[allow(clippy::cast_possible_truncation)]
fn now_ms() -> i64 {
    js_sys::Date::now() as i64
}

impl Watch {
    /// Read the open cell again whenever its journal or a balance changes.
    pub fn new(
        cell: RwSignal<Option<EnvironmentCell>>,
        journal: RwSignal<u64>,
        measured: RwSignal<u64>,
        replaying: RwSignal<bool>,
    ) -> Self {
        let clock = crate::freshness::clock();
        let paused = RwSignal::new(false);
        let time = RwSignal::new(now_ms());
        let feed = RwSignal::new(Feed::default());
        // Counts up when an action has been on screen for long enough.
        let shown = RwSignal::new(0_u64);
        let actions = Memo::new(move |before: Option<&BTreeMap<String, CardAction>>| {
            if replaying.get() {
                return feed.with(|feed| feed.on_cards_at(time.get()));
            }
            if let Some(before) = before
                && paused.get()
            {
                return before.clone();
            }
            shown.track();
            clock.track();
            feed.with(|feed| feed.on_cards(now_ms()))
        });
        let watch = Self {
            paused,
            replaying,
            time,
            feed,
            actions,
            effects: RwSignal::new(Vec::new()),
            clock,
            ticked: StoredValue::new(now_ms()),
        };
        let open = Memo::new(move |_| cell.with(|cell| cell.as_ref().map(|cell| cell.id.clone())));
        Effect::new(move |_| {
            open.track();
            watch.go_live();
        });
        on_cleanup(move || replaying.set(false));
        Effect::new(move |_| {
            clock.track();
            watch.tick();
        });
        crate::browser::reread(
            move || {
                journal.track();
                measured.track();
                open.with(Option::is_some)
            },
            move || async move {
                let Some(id) = open.get_untracked() else {
                    return;
                };
                let since = feed.try_maybe_update(|feed| feed.open(&id));
                // A failed read changes nothing. The next one catches up.
                let Ok(view) = crate::client::live(&id, since.unwrap_or_default()).await else {
                    return;
                };
                let is_live = !paused.get_untracked() && !replaying.get_untracked();
                let new = feed
                    .try_update(|feed| feed.take(&id, view, now_ms(), is_live))
                    .unwrap_or_default();
                set_timeout(
                    move || shown.update(|n| *n = n.wrapping_add(1)),
                    Duration::from_millis(SHORTEST_MS.unsigned_abs() + 20),
                );
                if is_live {
                    watch.show(new);
                }
            },
        );
        watch
    }

    fn server_ms(self) -> i64 {
        self.feed.with_untracked(|feed| feed.server_ms(now_ms()))
    }

    fn tick(self) {
        let now = now_ms();
        let passed = (now - self.ticked.get_value()).max(0);
        self.ticked.set_value(now);
        if self.paused.get_untracked() {
            return;
        }
        let server = self.server_ms();
        if !self.replaying.get_untracked() {
            self.time.set(server);
            return;
        }
        let from = self.time.get_untracked();
        let to = from + passed;
        self.time.set(to);
        if passed <= LONGEST_TICK_MS {
            let new = self.feed.with_untracked(|feed| {
                let new = |m: &&Move| m.at_ms > from && m.at_ms <= to;
                feed.moves().iter().filter(new).cloned().collect::<Vec<_>>()
            });
            self.show(new);
        }
    }

    pub fn toggle_pause(self) {
        if self.paused.get_untracked() {
            self.ticked.set_value(now_ms());
            self.paused.set(false);
            self.tick();
            // What was frozen halfway gets the time to finish.
            self.clear_later(
                self.effects
                    .with_untracked(|e| e.iter().map(|e| e.id).collect()),
            );
        } else {
            self.tick();
            self.paused.set(true);
        }
    }

    /// Show the moment this many seconds ago, and play on from there.
    pub fn go_back(self, seconds: i64) {
        let seconds = seconds.max(0);
        self.effects.set(Vec::new());
        self.ticked.set_value(now_ms());
        self.time.set(self.server_ms() - seconds * 1000);
        self.replaying.set(seconds > 0);
        if seconds == 0 {
            self.paused.set(false);
        }
    }

    pub fn go_live(self) {
        self.go_back(0);
    }

    /// How many seconds ago the moment on screen was.
    pub fn seconds_ago(self) -> i64 {
        self.clock.track();
        let time = self.time.get();
        if self.replaying.get() {
            ((self.server_ms() - time + 500) / 1000).max(1)
        } else {
            0
        }
    }

    fn show(self, new: Vec<Move>) {
        if new.is_empty() {
            return;
        }
        let new = new.into_iter().map(Change::new).collect::<Vec<_>>();
        let ids = new.iter().map(|effect| effect.id).collect();
        self.effects.update(|shown| live::admit(shown, new));
        self.clear_later(ids);
    }

    fn clear_later(self, ids: Vec<i64>) {
        set_timeout(
            move || {
                // Paused, they stay until the view runs again. By now the view
                // can also be gone.
                if self.paused.try_get_untracked() == Some(false) {
                    self.effects
                        .update(|shown| shown.retain(|e| !ids.contains(&e.id)));
                }
            },
            SHOWN,
        );
    }
}

/// `source`, standing still while `frozen`.
fn held<T: Clone + Send + Sync + 'static>(source: RwSignal<T>, frozen: Memo<bool>) -> RwSignal<T> {
    let shown = RwSignal::new(source.get_untracked());
    Effect::new(move |_| {
        if !frozen.get() {
            shown.set(source.get());
        }
    });
    shown
}

/// The cell as it was at the moment on screen. Its wiring is today's: only
/// balances and block heights go back.
#[derive(Clone, Copy)]
pub struct Scene {
    pub cell: RwSignal<Option<EnvironmentCell>>,
    pub telemetry: RwSignal<Option<SystemView>>,
    pub nodes: Memo<Vec<CanvasNode>>,
    pub relationships: Memo<Vec<Edge>>,
    /// The selected card and what it is connected to.
    pub focus: Memo<Option<Focus>>,
}
impl Scene {
    /// Also sets the clock for everything below the calling component.
    pub fn new(
        watch: Watch,
        cell: RwSignal<Option<EnvironmentCell>>,
        telemetry: RwSignal<Option<SystemView>>,
        selected: RwSignal<String>,
    ) -> Self {
        let frozen = Memo::new(move |_| watch.paused.get() || watch.replaying.get());
        let cell = held(cell, frozen);
        let read = held(telemetry, frozen);
        let telemetry = RwSignal::new(telemetry.get_untracked());
        Effect::new(move |_| {
            let mut system = read.get();
            if watch.replaying.get() {
                let at = watch.time.get();
                let id = cell.with(|cell| cell.as_ref().map(|cell| cell.id.clone()));
                let usage = system.as_mut().and_then(|system| {
                    system.cells.iter_mut().find(|u| Some(&u.id) == id.as_ref())
                });
                if let Some(usage) = usage {
                    *usage = watch
                        .feed
                        .with(|feed| crate::rewind::rewind(usage, feed.moves(), at));
                }
            }
            telemetry.set(system);
        });
        crate::freshness::follow(watch.time);
        let nodes = Memo::new(move |_| {
            cell.with(|cell| cell.as_ref().map(canvas_model::nodes))
                .unwrap_or_default()
        });
        let relationships = Memo::new(move |_| {
            let now = crate::freshness::now();
            cell.with(|cell| {
                let cell = cell.as_ref()?;
                Some(telemetry.with(|system| {
                    let usage = system.as_ref().and_then(|system| system.cell(&cell.id));
                    relationships::edges(cell, usage, now)
                }))
            })
            .unwrap_or_default()
        });
        let focus = Memo::new(move |_| {
            nodes.with(|nodes| {
                relationships
                    .with(|edges| selected.with(|selected| Focus::new(selected, nodes, edges)))
            })
        });
        Self {
            cell,
            telemetry,
            nodes,
            relationships,
            focus,
        }
    }
}
