//! The last seconds of a cell as lanes: one per component, with its actions as
//! bars and measured changes as links between lanes.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
use crate::{
    live::{self, Change, Feed, Shape},
    relationships::{Edge, EdgeKind},
};
use proofstorm_core::ComponentKind;
use proofstorm_view::Activity;
use std::collections::{BTreeMap, BTreeSet};

/// How much time the lanes show.
pub const WINDOW_MS: i64 = 40_000;
/// A bar is at least this long, since the journal keeps whole seconds.
const SHORTEST_BAR_MS: i64 = 400;
/// A bar's name needs at least this much time to be readable.
const SHORTEST_LABEL_MS: i64 = 1_500;
/// Names may run this far past the present, into the margin there.
const PAST_NOW_MS: i64 = 2_500;
/// A running bar this long has its name inside.
const LABEL_INSIDE_MS: i64 = 8_000;
/// How many actions at once a lane can tell apart.
const TRACKS: usize = 3;
/// In a bigger cell only new changes keep their amount.
const FRESH_MS: i64 = 3_000;
/// About how much time one letter covers.
const LETTER_MS: i64 = 320;
/// The lane for actions on no component in particular.
pub const WHOLE_CELL: &str = "";

/// Bitcoin, Lightning, then each mint with the wallets that hold its ecash.
pub fn order(components: &[(String, ComponentKind)], edges: &[Edge]) -> Vec<String> {
    let mut lanes = Vec::<String>::new();
    let mut add = |id: &str| {
        if !lanes.iter().any(|lane| lane == id) {
            lanes.push(id.into());
        }
    };
    let mut sorted = components.iter().collect::<Vec<_>>();
    sorted.sort();
    let of = |kind| sorted.iter().filter(move |c| c.1 == kind).map(|c| &c.0);
    for kind in [ComponentKind::Bitcoin, ComponentKind::Lightning] {
        for id in of(kind) {
            add(id);
        }
    }
    for mint in of(ComponentKind::Mint) {
        add(mint);
        let mut wallets = edges
            .iter()
            .filter(|edge| matches!(edge.kind, EdgeKind::Holding { .. }) && edge.to == *mint)
            .map(|edge| &edge.from)
            .collect::<Vec<_>>();
        wallets.sort();
        for id in wallets {
            add(id);
        }
    }
    for id in of(ComponentKind::Wallet) {
        add(id);
    }
    for component in &sorted {
        add(&component.0);
    }
    lanes
}

#[derive(Clone, Debug, PartialEq)]
pub struct Bar {
    pub sequence: u64,
    pub lane: String,
    pub from_ms: i64,
    /// `None` while it runs.
    pub to_ms: Option<i64>,
    /// Which of the lane's `tracks` it is in, when actions overlap.
    pub track: usize,
    pub title: String,
    pub agent: String,
    /// How it failed.
    pub failed: Option<String>,
    pub label: Label,
}
impl Bar {
    /// What a screen reader says for it.
    pub fn spoken(&self) -> String {
        let on = match self.lane.as_str() {
            WHOLE_CELL => "the whole cell",
            lane => lane,
        };
        let how = match (&self.failed, self.to_ms) {
            (Some(how), _) => how,
            (None, None) => "running",
            (None, Some(_)) => "done",
        };
        format!("{} by {} on {on}, {how}", self.title, self.agent)
    }
}
/// Where a bar's name goes, and for how much time there is room.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Label {
    None,
    Before(i64),
    After(i64),
    /// It takes the width there is.
    Inside,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Link {
    pub at_ms: i64,
    pub change: Change,
    /// The lanes it joins. A block has only one.
    pub from: String,
    pub to: String,
    /// The amount, where there is room for it.
    pub amount: Option<String>,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Picture {
    pub lanes: Vec<String>,
    /// How many actions overlap in a lane, if more than one.
    pub tracks: BTreeMap<String, usize>,
    pub bars: Vec<Bar>,
    pub links: Vec<Link>,
}
impl Picture {
    /// What happened in the `WINDOW_MS` before `at_ms`. `all` keeps a lane for
    /// every component. `focus` says which ones to show, if not all of them.
    pub fn new(
        feed: &Feed,
        order: &[String],
        at_ms: i64,
        all: bool,
        focus: Option<&dyn Fn(&str) -> bool>,
    ) -> Self {
        let (bars, tracks) = bars(feed, at_ms);
        let links = links(feed, at_ms, all);
        let mut active = bars
            .iter()
            .map(|bar| bar.lane.as_str())
            .collect::<BTreeSet<_>>();
        active.extend(links.iter().flat_map(|link| [&*link.from, &*link.to]));
        let mut lanes = order
            .iter()
            .filter(|id| focus.map_or(all || active.contains(id.as_str()), |focus| focus(id)))
            .cloned()
            .collect::<Vec<_>>();
        if focus.is_none() && active.contains(WHOLE_CELL) {
            lanes.push(WHOLE_CELL.into());
        }
        let shown = |id: &String| lanes.contains(id);
        let bars = bars.into_iter().filter(|bar| shown(&bar.lane)).collect();
        let mut links = links
            .into_iter()
            .filter(|link| shown(&link.from) && shown(&link.to))
            .collect::<Vec<_>>();
        make_room(&mut links, &lanes);
        Self {
            lanes,
            tracks,
            bars,
            links,
        }
    }
}

/// What an action did, in as few words as its row in the list.
pub fn title(activity: &Activity) -> String {
    match &activity.command {
        Some(command) => [command.program.as_deref(), Some(command.summary.as_str())]
            .into_iter()
            .flatten()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" "),
        None => proofstorm_view::action_title(activity.kind).into(),
    }
}

fn bars(feed: &Feed, at_ms: i64) -> (Vec<Bar>, BTreeMap<String, usize>) {
    let agents = feed.agents();
    let mut lanes = BTreeMap::<String, Vec<Bar>>::new();
    for activity in feed.activity() {
        let from_ms = activity.accepted_at_unix * 1000;
        let ended = activity
            .completed_at_unix
            .map(|at| (at * 1000).max(from_ms + SHORTEST_BAR_MS));
        if from_ms > at_ms || ended.is_some_and(|ended| ended < at_ms - WINDOW_MS) {
            continue;
        }
        let to_ms = ended.filter(|ended| *ended <= at_ms);
        let bar = Bar {
            sequence: activity.sequence,
            lane: WHOLE_CELL.into(),
            from_ms,
            to_ms,
            track: 0,
            title: title(activity),
            agent: live::agent_name(&activity.principal_id, &agents),
            failed: to_ms.and_then(|_| live::failure(activity)),
            label: Label::None,
        };
        if activity.components.is_empty() {
            lanes.entry(WHOLE_CELL.into()).or_default().push(bar);
            continue;
        }
        for component in &activity.components {
            lanes.entry(component.clone()).or_default().push(Bar {
                lane: component.clone(),
                ..bar.clone()
            });
        }
    }
    let mut tracks = BTreeMap::new();
    for (lane, bars) in &mut lanes {
        bars.sort_by_key(|bar| (bar.from_ms, bar.sequence));
        let used = stack(bars);
        if used > 1 {
            tracks.insert(lane.clone(), used);
        } else {
            label(bars, at_ms);
        }
    }
    (lanes.into_values().flatten().collect(), tracks)
}

/// Put bars that overlap in tracks of their own. Says how many it took.
fn stack(bars: &mut [Bar]) -> usize {
    let mut ends = Vec::<i64>::new();
    for bar in bars {
        let end = bar.to_ms.unwrap_or(i64::MAX);
        let free = ends.iter().position(|end| *end <= bar.from_ms);
        bar.track = match free {
            Some(track) => track,
            None if ends.len() < TRACKS => {
                ends.push(end);
                ends.len() - 1
            }
            None => TRACKS - 1,
        };
        ends[bar.track] = ends[bar.track].max(end);
    }
    ends.len()
}

/// Names go after a bar, and before one that still grows.
fn label(bars: &mut [Bar], at_ms: i64) {
    for index in 0..bars.len() {
        let next = bars.get(index + 1).map(|next| (next.from_ms, next.to_ms));
        let before = index.checked_sub(1).and_then(|before| bars[before].to_ms);
        let bar = &mut bars[index];
        let place = match (bar.to_ms, next) {
            (Some(to), None) => Label::After(at_ms - to + PAST_NOW_MS),
            // The next one still runs, so its name comes before it.
            (Some(to), Some((next, None))) => Label::After((next - to) / 2),
            (Some(to), Some((next, _))) => Label::After(next - to),
            (None, _) if at_ms - bar.from_ms >= LABEL_INSIDE_MS => Label::Inside,
            (None, _) => Label::Before(before.map_or(WINDOW_MS / 2, |end| (bar.from_ms - end) / 2)),
        };
        bar.label = match place {
            Label::After(room) | Label::Before(room) if room < SHORTEST_LABEL_MS => Label::None,
            place => place,
        };
    }
}

fn links(feed: &Feed, at_ms: i64, all: bool) -> Vec<Link> {
    feed.moves()
        .iter()
        .filter(|change| change.at_ms <= at_ms && change.at_ms > at_ms - WINDOW_MS)
        .map(|found| {
            let change = Change::new(found.clone());
            let (from, to) = match &change.shape {
                Shape::Bolt(line) | Shape::Ecash(line) => (line.from.clone(), line.to.clone()),
                Shape::Rings(component) => (component.clone(), component.clone()),
            };
            let labelled = from != to && (all || at_ms - found.at_ms < FRESH_MS);
            let signed = &change.changes[0].1;
            Link {
                at_ms: found.at_ms,
                amount: labelled.then(|| signed.trim_start_matches(['+', '−']).into()),
                change,
                from,
                to,
            }
        })
        .collect()
}

/// Amounts sit left of the middle of their link. The newest one goes first,
/// and the ones it would cover go without.
fn make_room(links: &mut [Link], lanes: &[String]) {
    let index = |id: &String| lanes.iter().position(|lane| lane == id).unwrap_or_default();
    // Twice the lane each one is at, and the time it covers.
    let mut taken = Vec::<(usize, i64, i64)>::new();
    for link in links.iter_mut().rev() {
        let Some(amount) = &link.amount else { continue };
        let letters = i64::try_from(amount.chars().count()).unwrap_or_default();
        let height = index(&link.from) + index(&link.to);
        let (from, to) = (link.at_ms - LETTER_MS * (letters + 3), link.at_ms);
        if taken
            .iter()
            .any(|other| other.0.abs_diff(height) < 2 && from < other.2 && other.1 < to)
        {
            link.amount = None;
        } else {
            taken.push((height, from, to));
        }
    }
}

#[cfg(test)]
#[path = "timeline_tests.rs"]
mod tests;
