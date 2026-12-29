//! Where a cell's cards are. Decides what to place and when, and keeps every
//! card where it is afterwards. Plain geometry with no browser code, so tests
//! run natively.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
use crate::{
    arrange::{arrange, columns, number},
    canvas_model::{self, CanvasNode, CardStyle, Positions, world_position},
    relationships::Edge,
    topology::Web,
};
use proofstorm_core::ComponentKind;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    f64::consts::PI,
};

pub type Point = (f64, f64);

/// Where a cell's cards are, saved per browser.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Layout {
    pub style: CardStyle,
    pub positions: Positions,
    /// Cards the person moved. The canvas never moves these.
    pub dragged: BTreeSet<String>,
    /// Cards placed before they had a line. Each moves once, to its first one.
    pub loose: BTreeSet<String>,
}

impl Layout {
    /// Place whatever has no place yet. Everything already placed stays put,
    /// apart from a loose card that now has a line. Returns the styled cards.
    pub fn update(&mut self, mut nodes: Vec<CanvasNode>, edges: &[Edge]) -> Vec<CanvasNode> {
        self.positions.retain(|_, p| {
            p.0.is_finite() && p.1.is_finite() && p.0.abs() < 1e7 && p.1.abs() < 1e7
        });
        let wanted = CardStyle::for_count(nodes.len());
        let started = nodes
            .iter()
            .any(|n| n.parent.is_none() && self.positions.contains_key(&n.id));
        if !started || (wanted > self.style && wanted == CardStyle::Columns) {
            *self = Self {
                style: wanted,
                ..Self::default()
            };
            canvas_model::restyle(&mut nodes, wanted);
            self.arrange(&nodes, edges);
        } else {
            canvas_model::restyle(&mut nodes, self.style);
            if wanted > self.style {
                self.shrink(&mut nodes, wanted);
            }
            if self.style == CardStyle::Columns {
                columns(&nodes, &mut self.positions);
            } else {
                self.slot_in(&nodes, edges);
            }
        }
        canvas_model::place_nested(&nodes, &mut self.positions);
        nodes
    }

    fn arrange(&mut self, nodes: &[CanvasNode], edges: &[Edge]) {
        if self.style == CardStyle::Columns {
            columns(nodes, &mut self.positions);
            return;
        }
        let web = Web::new(nodes, edges);
        let centers = arrange(&web, self.style);
        for (index, center) in centers.into_iter().enumerate() {
            self.put(web.cards[index].node, center);
            if web.lines_at(index).next().is_none() {
                self.loose.insert(web.cards[index].node.id.clone());
            }
        }
    }

    /// Make room for more cards without moving any of their centers.
    fn shrink(&mut self, nodes: &mut [CanvasNode], style: CardStyle) {
        let centers = nodes
            .iter()
            .filter(|n| n.parent.is_none() && self.positions.contains_key(&n.id))
            .map(|n| (n.id.clone(), self.center(n)))
            .collect::<BTreeMap<_, _>>();
        self.style = style;
        canvas_model::restyle(nodes, style);
        for node in nodes.iter() {
            if let Some(center) = centers.get(&node.id) {
                self.put(node, *center);
            } else {
                self.positions.remove(&node.position_key());
            }
        }
    }

    fn slot_in(&mut self, nodes: &[CanvasNode], edges: &[Edge]) {
        let web = Web::new(nodes, edges);
        let id = |index: usize| &web.cards[index].node.id;
        // A new nested card makes its owner taller, which may no longer fit.
        let grown = nodes
            .iter()
            .filter(|n| !self.positions.contains_key(&n.position_key()))
            .filter_map(|n| n.parent.as_ref())
            .filter(|owner| self.positions.contains_key(*owner) && !self.dragged.contains(*owner))
            .filter_map(|owner| web.index(owner))
            .collect::<BTreeSet<_>>();
        for index in grown {
            self.settle_card(&web, index);
        }
        let mut order = (0..web.cards.len()).collect::<Vec<_>>();
        order.sort_by_key(|index| web.depth[*index]);
        for index in order {
            let near = web.parent[index].filter(|p| self.positions.contains_key(id(*p)));
            let lined = web.lines_at(index).next().is_some();
            let placed = self.positions.contains_key(id(index));
            let joins = lined
                && self.loose.remove(id(index))
                && near.is_some()
                && !self.dragged.contains(id(index));
            if placed && !joins {
                continue;
            }
            self.positions.remove(id(index));
            let start = near.map_or_else(
                || self.below(nodes),
                |parent| self.center(web.cards[parent].node),
            );
            let spot = self.free_spot(&web, index, start);
            self.put(web.cards[index].node, spot);
            if !lined {
                self.loose.insert(id(index).clone());
            }
        }
    }

    /// Everything that moves along when `id` is dragged: what depends on it.
    pub fn followers(&self, id: &str, nodes: &[CanvasNode], edges: &[Edge]) -> Vec<String> {
        let web = Web::new(nodes, edges);
        let Some(index) = web.index(id).filter(|index| {
            self.style != CardStyle::Columns
                && web.cards[*index].node.kind != ComponentKind::Bitcoin
        }) else {
            return Vec::new();
        };
        let mut found = web.children(index);
        let mut next = 0;
        while next < found.len() {
            found.extend(web.children(found[next]));
            next += 1;
        }
        found
            .into_iter()
            .map(|index| web.cards[index].node.id.clone())
            .collect()
    }

    /// Move a card and its followers while the person drags it.
    pub fn drag(&mut self, id: &str, followers: &[String], delta: Point, nodes: &[CanvasNode]) {
        for node in nodes
            .iter()
            .filter(|n| n.id == id || followers.contains(&n.id))
        {
            canvas_model::move_node(node, nodes, &mut self.positions, delta);
        }
    }

    /// Finish a drag. The card stays where it was put, and followers that ended
    /// up on another card move to the nearest free spot.
    pub fn drop_card(
        &mut self,
        id: &str,
        followers: &[String],
        nodes: &[CanvasNode],
        edges: &[Edge],
    ) {
        let web = Web::new(nodes, edges);
        if web.index(id).is_some() {
            self.dragged.insert(id.to_owned());
        }
        for index in followers.iter().filter_map(|id| web.index(id)) {
            self.settle_card(&web, index);
        }
    }

    fn settle_card(&mut self, web: &Web, index: usize) {
        let node = web.cards[index].node;
        let spot = self.free_spot(web, index, self.center(node));
        self.put(node, spot);
    }

    fn center(&self, node: &CanvasNode) -> (f64, f64) {
        let (x, y) = world_position(node, &self.positions);
        let (width, height) = node.footprint();
        (
            x - node.outset() + width / 2.0,
            y - node.outset() + height / 2.0,
        )
    }

    fn put(&mut self, node: &CanvasNode, center: (f64, f64)) {
        let (width, height) = node.footprint();
        self.positions.insert(
            node.id.clone(),
            // Whole numbers, so a saved layout reads back exactly the same.
            (
                (center.0 - width / 2.0 + node.outset()).round(),
                (center.1 - height / 2.0 + node.outset()).round(),
            ),
        );
    }

    /// Just under everything, for a card with nothing to be next to.
    fn below(&self, nodes: &[CanvasNode]) -> (f64, f64) {
        let placed = nodes
            .iter()
            .filter(|n| self.positions.contains_key(&n.id))
            .cloned()
            .collect::<Vec<_>>();
        let (left, _, right, bottom) = canvas_model::bounds(&placed, &self.positions);
        (
            f64::midpoint(left, right),
            bottom + self.style.pick(120.0, 60.0, 40.0),
        )
    }

    /// The nearest place to `start` where the card touches no other, trying
    /// first the side that faces away from the middle of the cell.
    fn free_spot(&self, web: &Web, index: usize, start: (f64, f64)) -> (f64, f64) {
        let (width, height) = web.cards[index].size;
        let margin = self.style.pick(28.0, 16.0, 10.0);
        let others = web
            .cards
            .iter()
            .enumerate()
            .filter(|(other, card)| *other != index && self.positions.contains_key(&card.node.id))
            .map(|(_, card)| (self.center(card.node), card.size))
            .collect::<Vec<_>>();
        let free = |(x, y): (f64, f64)| {
            others.iter().all(|((ox, oy), (ow, oh))| {
                (x - ox).abs() >= f64::midpoint(width, *ow) + margin
                    || (y - oy).abs() >= f64::midpoint(height, *oh) + margin
            })
        };
        if free(start) {
            return start;
        }
        let count = number(others.len()).max(1.0);
        let middle = others.iter().fold((0.0, 0.0), |sum, ((x, y), _)| {
            (sum.0 + x / count, sum.1 + y / count)
        });
        let outward = (start.1 - middle.1).atan2(start.0 - middle.0);
        let mut radius = 0.0;
        loop {
            radius += 14.0;
            for step in 0..32_u32 {
                // 0, 1, -1, 2, -2, … sixteenths of a half turn from outward.
                let side = if step % 2 == 0 { -1.0 } else { 1.0 };
                let angle = outward + side * f64::from(step.div_ceil(2)) * PI / 16.0;
                let spot = (
                    start.0 + radius * angle.cos(),
                    start.1 + radius * angle.sin(),
                );
                if free(spot) {
                    return spot;
                }
            }
        }
    }
}

/// What stays bright while a card is selected.
#[derive(Clone, Debug, PartialEq)]
pub struct Focus {
    /// The card with everything nested in it.
    group: BTreeSet<String>,
    /// The groups a line joins it to.
    near: BTreeSet<String>,
}
impl Focus {
    pub fn new(selected: &str, nodes: &[CanvasNode], edges: &[Edge]) -> Option<Self> {
        let root = |id: &str| {
            let node = nodes.iter().find(|n| n.id == id)?;
            Some(node.parent.clone().unwrap_or_else(|| node.id.clone()))
        };
        let selected = root(selected)?;
        let near = edges
            .iter()
            .filter_map(|edge| {
                let (from, to) = (root(&edge.from)?, root(&edge.to)?);
                if from == selected {
                    Some(to)
                } else {
                    (to == selected).then_some(from)
                }
            })
            .collect::<BTreeSet<_>>();
        let within = |roots: &dyn Fn(&str) -> bool| {
            nodes
                .iter()
                .filter(|n| roots(n.parent.as_ref().unwrap_or(&n.id)))
                .map(|n| n.id.clone())
                .collect()
        };
        Some(Self {
            group: within(&|id| id == selected),
            near: within(&|id| near.contains(id)),
        })
    }
    pub fn card(&self, id: &str) -> bool {
        self.group.contains(id) || self.near.contains(id)
    }
    pub fn line(&self, edge: &Edge) -> bool {
        self.group.contains(&edge.from) || self.group.contains(&edge.to)
    }
}

/// A soft outline around each Lightning node and what depends on it, by node.
pub fn territories(
    nodes: &[CanvasNode],
    edges: &[Edge],
    layout: &Layout,
) -> BTreeMap<String, String> {
    if layout.style == CardStyle::Columns {
        return BTreeMap::new();
    }
    let web = Web::new(nodes, edges);
    let padding = layout.style.pick(26.0, 18.0, 12.0);
    web.cards
        .iter()
        .filter(|card| card.node.kind == ComponentKind::Lightning)
        .filter_map(|card| {
            let mut corners = Vec::new();
            let followers = layout.followers(&card.node.id, nodes, edges);
            for index in followers
                .iter()
                .chain([&card.node.id])
                .filter_map(|id| web.index(id))
                // A wallet that holds ecash at two mints belongs to neither.
                .filter(|index| {
                    web.cards[*index].node.kind != ComponentKind::Wallet
                        || web.lines_at(*index).count() == 1
                })
            {
                let (x, y) = layout.center(web.cards[index].node);
                let (width, height) = web.cards[index].size;
                let (w, h) = (width / 2.0 + padding, height / 2.0 + padding);
                corners.extend([
                    (x - w, y - h),
                    (x + w, y - h),
                    (x - w, y + h),
                    (x + w, y + h),
                ]);
            }
            // Four corners are the node alone.
            (corners.len() > 4).then(|| (card.node.id.clone(), outline(corners)))
        })
        .collect()
}

/// The path around the outermost of `points`.
fn outline(mut points: Vec<Point>) -> String {
    points.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
    let half = |points: &mut dyn Iterator<Item = Point>| {
        let mut hull = Vec::<Point>::new();
        for point in points {
            while let [.., a, b] = hull[..]
                && (b.0 - a.0) * (point.1 - a.1) <= (b.1 - a.1) * (point.0 - a.0)
            {
                hull.pop();
            }
            hull.push(point);
        }
        hull.pop();
        hull
    };
    let mut hull = half(&mut points.iter().copied());
    hull.extend(half(&mut points.iter().rev().copied()));
    let corners = hull
        .iter()
        .map(|(x, y)| format!("{x:.0} {y:.0}"))
        .collect::<Vec<_>>();
    format!("M {} Z", corners.join(" L "))
}

#[cfg(test)]
#[path = "layout_tests.rs"]
mod tests;
