//! What is happening in the open cell: the actions on each component, and
//! which measured changes to show. Nothing here says an action caused a change.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
use crate::{
    arrange::number,
    relationships::{channel_edge, holding_edge, msat as msats},
};
use proofstorm_core::OperationPhase;
use proofstorm_view::{Activity, LIVE_SECONDS, LiveView, Move, MoveKind};
use std::collections::{BTreeMap, BTreeSet};

/// An action shows for at least this long, even if it was over sooner.
pub const SHORTEST_MS: i64 = 1_200;
/// Readings further apart than this say so next to the amount.
const NET_AFTER_MS: i64 = 10_000;
/// More changes than this at once only show as new values.
const EFFECTS_AT_ONCE: usize = 6;

struct Seen {
    activity: Activity,
    /// When this browser first heard of it. `None` for what had already
    /// happened when the cell was opened.
    at_ms: Option<i64>,
}

/// The recent past of one cell, put together from small reads.
#[derive(Default)]
pub struct Feed {
    cell: String,
    actions: BTreeMap<u64, Seen>,
    /// Measured changes, oldest first.
    moves: Vec<Move>,
    /// The server left out older actions.
    truncated: bool,
    last_move: Option<i64>,
    /// The server's clock minus this browser's.
    ahead_ms: i64,
    read_ms: i64,
}
impl Feed {
    /// Start again if this is another cell. Says whether it was, and from when
    /// to read, in unix seconds. Reads overlap, since the journal keeps whole
    /// seconds.
    pub fn open(&mut self, cell: &str) -> (bool, i64) {
        let new = self.cell != cell;
        if new {
            *self = Self {
                cell: cell.into(),
                ..Self::default()
            };
        }
        (new, (self.read_ms / 1000 - 2).max(0))
    }

    /// Take in one read, and return the changes it reports for the first time.
    /// `forget` drops what is too old to replay, unless it is on screen.
    pub fn take(&mut self, cell: &str, view: LiveView, now_ms: i64, forget: bool) -> Vec<Move> {
        if self.cell != cell {
            return Vec::new();
        }
        let first = self.last_move.is_none();
        self.read_ms = view.now_ms;
        self.ahead_ms = view.now_ms - now_ms;
        for activity in view.activity {
            let at_ms = (!first).then_some(now_ms);
            self.actions
                .entry(activity.sequence)
                .and_modify(|seen| seen.activity = activity.clone())
                .or_insert(Seen { activity, at_ms });
        }
        if forget {
            let oldest = view.now_ms / 1000 - LIVE_SECONDS;
            self.actions.retain(|_, seen| {
                seen.activity
                    .completed_at_unix
                    .is_none_or(|at| at >= oldest)
            });
            self.moves.retain(|m| m.at_ms >= oldest * 1000);
        }
        let last = self.last_move.unwrap_or(i64::MIN);
        // Zero: later reads report every move, also when there were none yet.
        self.last_move = Some(view.moves.iter().map(|m| m.id).fold(last.max(0), i64::max));
        let new = view
            .moves
            .into_iter()
            .filter(|m| m.id > last)
            .collect::<Vec<_>>();
        self.moves.extend(new.iter().cloned());
        if first {
            // What happened before the cell was opened is history.
            self.truncated = view.truncated;
            return Vec::new();
        }
        new
    }

    /// The server's time when this browser's clock says `now_ms`.
    pub fn server_ms(&self, now_ms: i64) -> i64 {
        now_ms + self.ahead_ms
    }
    pub fn moves(&self) -> &[Move] {
        &self.moves
    }
    pub fn activity(&self) -> impl Iterator<Item = &Activity> {
        self.actions.values().map(|seen| &seen.activity)
    }
    pub fn truncated(&self) -> bool {
        self.truncated
    }

    /// The newest action of every component that has something to show.
    pub fn on_cards(&self, now_ms: i64) -> BTreeMap<String, CardAction> {
        self.cards(|seen| {
            let runs = seen.activity.completed_at_unix.is_none()
                || seen.at_ms.is_some_and(|at| now_ms - at < SHORTEST_MS);
            Some(seen.state(runs, self.server_ms(now_ms)))
        })
    }
    /// The same, at an earlier moment on the server's clock.
    pub fn on_cards_at(&self, at_ms: i64) -> BTreeMap<String, CardAction> {
        self.cards(|seen| {
            let started = seen.activity.accepted_at_unix * 1000;
            let runs = seen
                .activity
                .completed_at_unix
                .is_none_or(|ended| at_ms < (ended * 1000).max(started + SHORTEST_MS));
            (started <= at_ms).then(|| seen.state(runs, at_ms))
        })
    }

    pub fn agents(&self) -> BTreeSet<&str> {
        self.activity().map(|a| a.principal_id.as_str()).collect()
    }

    /// `state` says how an action looks, or nothing if it hadn't begun.
    fn cards(&self, state: impl Fn(&Seen) -> Option<State>) -> BTreeMap<String, CardAction> {
        let agents = self.agents();
        let mut cards = BTreeMap::<String, CardAction>::new();
        // By sequence, so a newer action replaces an older one.
        for seen in self.actions.values() {
            let Some(state) = state(seen) else { continue };
            for component in &seen.activity.components {
                let others = match cards.get(component) {
                    Some(old) if matches!(old.state, State::Running(_)) => {
                        if !matches!(state, State::Running(_)) {
                            // Something finished after it, but this still runs.
                            continue;
                        }
                        old.others + 1
                    }
                    _ => 0,
                };
                cards.insert(
                    component.clone(),
                    CardAction {
                        agent: agent_name(&seen.activity.principal_id, &agents),
                        principal: seen.activity.principal_id.clone(),
                        others,
                        state: state.clone(),
                    },
                );
            }
        }
        cards.retain(|_, card| card.state != State::Quiet);
        cards
    }
}
impl Seen {
    fn state(&self, runs: bool, at_ms: i64) -> State {
        if !runs {
            return failure(&self.activity).map_or(State::Quiet, State::Failed);
        }
        let now = at_ms / 1000;
        let ends = self.activity.completed_at_unix.unwrap_or(now).min(now);
        State::Running((ends - self.activity.accepted_at_unix).max(0))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    /// Pending or running, for this many seconds.
    Running(i64),
    /// How the last action on this component failed.
    Failed(String),
    /// The last action ended well.
    Quiet,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CardAction {
    pub agent: String,
    /// The agent's full name.
    pub principal: String,
    /// How many more actions run on this component.
    pub others: usize,
    pub state: State,
}
impl CardAction {
    /// The two ends of the tag above the card.
    pub fn tag(&self) -> (String, String) {
        match &self.state {
            State::Running(seconds) if self.others > 0 => {
                (format!("{} +{}", self.agent, self.others), age(*seconds))
            }
            State::Running(seconds) => (self.agent.clone(), age(*seconds)),
            State::Failed(how) => (how.clone(), self.agent.clone()),
            State::Quiet => Default::default(),
        }
    }
}

/// A command that exited non-zero failed, whatever the action's phase.
pub fn failure(activity: &Activity) -> Option<String> {
    if activity.native_timed_out == Some(true) {
        return Some("timed out".into());
    }
    match activity.native_exit_code {
        Some(0) => None,
        Some(code) => Some(format!("exit {code}")),
        None => (activity.phase == OperationPhase::Failed).then(|| "failed".into()),
    }
}

pub fn age(seconds: i64) -> String {
    match seconds {
        ..60 => format!("{seconds}s"),
        60..3600 => format!("{}m {:02}s", seconds / 60, seconds % 60),
        _ => format!("{}h {:02}m", seconds / 3600, seconds / 60 % 60),
    }
}

/// `claude-3983866c…` reads as `claude`. When two agents share that name, a
/// little of what follows tells them apart.
pub fn agent_name(principal: &str, all: &BTreeSet<&str>) -> String {
    fn split(principal: &str) -> Option<(&str, &str)> {
        let (name, id) = principal.rsplit_once('-')?;
        let long = id.len() >= 8 && id.chars().all(|c| c.is_ascii_hexdigit());
        (long && !name.is_empty()).then_some((name, id))
    }
    let Some((name, id)) = split(principal) else {
        return principal.into();
    };
    let shared = all
        .iter()
        .any(|other| *other != principal && split(other).map_or(*other, |(name, _)| name) == name);
    if shared {
        format!("{name} {}", &id[..4])
    } else {
        name.into()
    }
}

/// One measured change on its way across the canvas.
#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    pub id: i64,
    pub shape: Shape,
    pub label: String,
    /// What each component gained or lost.
    pub changes: Vec<(String, String)>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Shape {
    Bolt(Line),
    Ecash(Line),
    /// Rings around a component.
    Rings(String),
}
impl Shape {
    /// The CSS type that gives it its color.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Bolt(_) => "lightning",
            Self::Ecash(_) => "wallet",
            Self::Rings(_) => "bitcoin",
        }
    }
}
/// A line on the canvas, from the side that lost to the side that gained.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    /// The edge's ID. It may be gone, or not there yet.
    pub edge: String,
    pub from: String,
    pub to: String,
}
impl Change {
    pub fn new(change: Move) -> Self {
        let apart = change.at_ms - change.from_ms;
        let net = if apart > NET_AFTER_MS {
            format!(" net over {}", age((apart + 500) / 1000))
        } else {
            String::new()
        };
        let (shape, label, changes) = match change.kind {
            MoveKind::Channel {
                channel,
                from,
                to,
                msat,
            } => {
                let amount = format!("{} sat", msats(msat));
                let changes = vec![
                    (from.clone(), format!("−{amount}")),
                    (to.clone(), format!("+{amount}")),
                ];
                let edge = channel_edge(&channel);
                let label = format!("{amount}{net}");
                (Shape::Bolt(Line { edge, from, to }), label, changes)
            }
            MoveKind::Ecash {
                wallet,
                mint,
                sat,
                gained,
            } => {
                let amount = format!("{} sat", crate::model::sat(sat));
                let edge = holding_edge(&wallet, &mint);
                let signed = format!("{}{amount}", if gained { "+" } else { "−" });
                // The mint's card counts the ecash these wallets hold, so both
                // cards change alike.
                let changes = vec![(wallet.clone(), signed.clone()), (mint.clone(), signed)];
                let (from, to) = if gained {
                    (mint, wallet)
                } else {
                    (wallet, mint)
                };
                let label = format!("{amount}{net}");
                (Shape::Ecash(Line { edge, from, to }), label, changes)
            }
            MoveKind::Block {
                component,
                before,
                height,
            } => {
                let blocks = height.saturating_sub(before);
                let label = format!(
                    "+{} block{}{net}",
                    crate::model::sat(blocks),
                    if blocks == 1 { "" } else { "s" }
                );
                (
                    Shape::Rings(component.clone()),
                    label.clone(),
                    vec![(component, label)],
                )
            }
        };
        Self {
            id: change.id,
            label,
            shape,
            changes,
        }
    }
    /// What it is drawn on. Two at once there would cover each other.
    fn place(&self) -> &str {
        match &self.shape {
            Shape::Bolt(line) | Shape::Ecash(line) => &line.edge,
            Shape::Rings(component) => component,
        }
    }
}

/// Add new changes to the ones on screen. A newer one takes over its line, and
/// what doesn't fit is left out: the values on the cards still change.
pub fn admit(shown: &mut Vec<Change>, new: impl IntoIterator<Item = Change>) {
    for effect in new {
        shown.retain(|old| old.place() != effect.place());
        if shown.len() < EFFECTS_AT_ONCE {
            shown.push(effect);
        }
    }
}

type Point = (f64, f64);

/// How many of the changes shown before `id` touch the same component. Their
/// amounts take the rows under its card first.
pub fn earlier(shown: &[Change], id: i64, component: &str) -> u32 {
    shown
        .iter()
        .take_while(|change| change.id != id)
        .flat_map(|change| &change.changes)
        .map(|(touched, _)| u32::from(touched == component))
        .sum()
}

/// A bolt along a line. The same change always strikes the same way.
pub fn bolt(points: &[Point], id: i64) -> String {
    let last = points.len().saturating_sub(1);
    let length = points
        .windows(2)
        .map(|p| (p[1].0 - p[0].0).hypot(p[1].1 - p[0].1))
        .sum::<f64>();
    // A bend about every 30 units, so that a short line doesn't curl up.
    let bends = (4..=last.min(12))
        .take_while(|bends| length / 30.0 >= number(*bends))
        .last()
        .unwrap_or(3);
    let swing = (length * 0.12).clamp(3.0, 16.0);
    let mut seed = id.unsigned_abs().wrapping_mul(2) + 1;
    path((0..=bends).filter_map(|bend| {
        let index = bend * last / bends;
        let (x, y) = *points.get(index)?;
        if index == 0 || index == last {
            return Some((x, y));
        }
        let (a, b) = (points[index - 1], points[index + 1]);
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let across = dx.hypot(dy).max(1.0);
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        let part = f64::from(u8::try_from(seed >> 56).unwrap_or_default()) / 255.0;
        // Side to side, by at least a third of the swing.
        let side = if bend % 2 == 0 { 1.0 } else { -1.0 };
        let off = side * swing * (0.35 + 0.65 * part);
        Some((x - dy / across * off, y + dx / across * off))
    }))
}

pub fn path(points: impl IntoIterator<Item = Point>) -> String {
    use std::fmt::Write;
    let mut path = String::new();
    for (x, y) in points {
        let command = if path.is_empty() { 'M' } else { 'L' };
        let _ = write!(path, "{command}{x:.1} {y:.1} ");
    }
    path.trim_end().into()
}

#[cfg(test)]
#[path = "live_tests.rs"]
mod tests;
