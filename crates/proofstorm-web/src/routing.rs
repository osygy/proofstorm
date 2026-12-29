//! Draws each line between two cards without letting it vanish behind a third.
//! A line runs straight when the way is clear, and otherwise takes the smallest
//! bend that avoids every other card, or failing that the one that hides least.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
use crate::{
    canvas_model::{CanvasNode, CardStyle, Positions, world_position},
    relationships::Edge,
};
use std::collections::BTreeMap;

type Point = (f64, f64);

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Geometry {
    pub path: String,
    /// Evenly timed steps along the line, both ends included.
    pub points: Vec<Point>,
    /// Left, top, right and bottom of the line.
    pub bounds: (f64, f64, f64, f64),
}
impl Geometry {
    fn new(path: String, at: impl Fn(f64) -> Point) -> Self {
        let points = (0..=PIECES)
            .map(|piece| at(f64::from(piece) / f64::from(PIECES)))
            .collect::<Vec<_>>();
        let (x, y) = points[0];
        let bounds = points.iter().fold((x, y, x, y), |edge, &(x, y)| {
            (edge.0.min(x), edge.1.min(y), edge.2.max(x), edge.3.max(y))
        });
        Self {
            path,
            points,
            bounds,
        }
    }
}

/// Bends to try, as the distance from the straight line over its length.
const BENDS: [f64; 11] = [
    0.0, 0.14, -0.14, 0.28, -0.28, 0.45, -0.45, 0.68, -0.68, 0.95, -0.95,
];
/// Where along the line the bend peaks.
const PEAKS: [f64; 3] = [0.5, 0.28, 0.72];
/// How close a line may pass to a card it doesn't belong to.
const CLEARANCE: f64 = 9.0;
/// Straight pieces a curve is checked in.
const PIECES: u32 = 16;

/// The path of every line, by edge ID.
pub fn routes(
    nodes: &[CanvasNode],
    edges: &[Edge],
    positions: &Positions,
) -> BTreeMap<String, Geometry> {
    let boxes = nodes
        .iter()
        .map(|node| Frame::new(node, positions))
        .collect::<Vec<_>>();
    let find = |id: &str| nodes.iter().position(|n| n.id == id);
    edges
        .iter()
        .filter_map(|edge| {
            let (from, to) = (find(&edge.from)?, find(&edge.to)?);
            let geometry = if nodes[from].style == CardStyle::Columns {
                between_columns(boxes[from], boxes[to], edge.lane)
            } else {
                trace(&boxes, from, to, edge.lane).0.geometry()
            };
            Some((edge.id.clone(), geometry))
        })
        .collect()
}

#[derive(Clone, Copy, Debug)]
struct Frame {
    center: Point,
    half: Point,
    /// Part of a stack, so a line may have to leave from its side.
    stacked: bool,
}
impl Frame {
    fn new(node: &CanvasNode, positions: &Positions) -> Self {
        let (x, y) = world_position(node, positions);
        let half = (node.width() / 2.0, node.height() / 2.0);
        Self {
            center: (x + half.0, y + half.1),
            half,
            stacked: node.parent.is_some() || node.children_height > 0.0,
        }
    }
    fn contains(&self, point: Point) -> bool {
        (point.0 - self.center.0).abs() < self.half.0
            && (point.1 - self.center.1).abs() < self.half.1
    }
    /// The middle of the side that faces `other`.
    fn side(&self, other: &Self) -> Point {
        let side = if other.center.0 < self.center.0 {
            -self.half.0
        } else {
            self.half.0
        };
        (self.center.0 + side, self.center.1)
    }
    /// Whether the piece from `a` to `b` passes within `CLEARANCE`.
    fn blocks(&self, a: Point, b: Point) -> bool {
        let mut enter = 0.0_f64;
        let mut leave = 1.0_f64;
        for (start, step, center, half) in [
            (a.0, b.0 - a.0, self.center.0, self.half.0 + CLEARANCE),
            (a.1, b.1 - a.1, self.center.1, self.half.1 + CLEARANCE),
        ] {
            if step.abs() < 1e-9 {
                if (start - center).abs() >= half {
                    return false;
                }
                continue;
            }
            let near = (center - half - start) / step;
            let far = (center + half - start) / step;
            enter = enter.max(near.min(far));
            leave = leave.min(near.max(far));
        }
        enter < leave
    }
}

/// A quadratic curve: start, pull point, end.
#[derive(Clone, Copy, Debug)]
struct Curve(Point, Point, Point);
impl Curve {
    /// The point that mixes `a` and `b`: on the curve when they are equal.
    fn blend(&self, a: f64, b: f64) -> Point {
        let mix = |p0: f64, p1: f64, p2: f64| {
            (1.0 - a) * (1.0 - b) * p0 + ((1.0 - a) * b + a * (1.0 - b)) * p1 + a * b * p2
        };
        (
            mix(self.0.0, self.1.0, self.2.0),
            mix(self.0.1, self.1.1, self.2.1),
        )
    }
    fn at(&self, u: f64) -> Point {
        self.blend(u, u)
    }
    fn part(&self, from: f64, to: f64) -> Self {
        Self(self.at(from), self.blend(from, to), self.at(to))
    }
    /// Cut off what lies under the two cards it joins.
    fn trim(&self, from: &Frame, to: &Frame) -> Self {
        let leaves = |card: &Frame, at: &dyn Fn(f64) -> f64| {
            let (mut inside, mut outside) = (0.0, 0.5);
            if !card.contains(self.at(at(0.0))) {
                return at(0.0);
            }
            for _ in 0..12 {
                let middle = f64::midpoint(inside, outside);
                if card.contains(self.at(at(middle))) {
                    inside = middle;
                } else {
                    outside = middle;
                }
            }
            at(outside)
        };
        self.part(leaves(from, &|u| u), leaves(to, &|u| 1.0 - u))
    }
    fn geometry(&self) -> Geometry {
        let round = |value: f64| (value * 10.0).round() / 10.0;
        let path = format!(
            "M {} {} Q {} {} {} {}",
            round(self.0.0),
            round(self.0.1),
            round(self.1.0),
            round(self.1.1),
            round(self.2.0),
            round(self.2.1)
        );
        Geometry::new(path, |u| self.at(u))
    }
}

/// The clearest curve between two cards, and how many of its pieces a card
/// still hides.
fn trace(frames: &[Frame], from: usize, to: usize, lane: usize) -> (Curve, u32) {
    let (start, end) = (&frames[from], &frames[to]);
    let (dx, dy) = (end.center.0 - start.center.0, end.center.1 - start.center.1);
    let length = dx.hypot(dy).max(1.0);
    // Lines that join the same two cards run side by side: 0, +1, -1, +2, …
    // Counted from the left end, so the direction of a line doesn't matter.
    let side = if start.center <= end.center {
        1.0
    } else {
        -1.0
    };
    let step = f64::from(u32::try_from(lane.div_ceil(2)).unwrap_or(0));
    let shift = side * step * if lane.is_multiple_of(2) { -16.0 } else { 16.0 };
    // From the middle of each card, or from the side of one in a stack.
    let anchors = |card: &Frame, other: &Frame| {
        let middle = (
            card.center.0 - dy / length * shift,
            card.center.1 + dx / length * shift,
        );
        let side = card.side(other);
        let side = (side.0, side.1 + shift * dx.signum());
        [Some(middle), card.stacked.then_some(side)]
            .into_iter()
            .flatten()
    };
    let ends = anchors(start, end)
        .flat_map(|a| anchors(end, start).map(move |b| (a, b)))
        .collect::<Vec<_>>();
    // Only cards a bent line could reach.
    let reach = length * 0.6;
    let within = |card: &Frame, axis: fn(Point) -> f64| {
        let (a, b) = (axis(start.center), axis(end.center));
        axis(card.center) + axis(card.half) > a.min(b) - reach
            && axis(card.center) - axis(card.half) < a.max(b) + reach
    };
    let near = frames
        .iter()
        .enumerate()
        .filter(|(index, card)| {
            *index != from && *index != to && within(card, |p| p.0) && within(card, |p| p.1)
        })
        .map(|(_, card)| card)
        .collect::<Vec<_>>();
    let hidden = |curve: &Curve, most: u32| {
        let mut count = 0;
        let mut last = curve.at(0.0);
        for piece in 1..=PIECES {
            let next = curve.at(f64::from(piece) / f64::from(PIECES));
            let own = piece < PIECES && (start.contains(next) || end.contains(next));
            count += u32::from(own || near.iter().any(|card| card.blocks(last, next)));
            last = next;
            if count >= most {
                break;
            }
        }
        count
    };
    let mut best = (Curve(start.center, start.center, end.center), u32::MAX);
    for bend in BENDS {
        let peaks = if bend == 0.0 { &PEAKS[..1] } else { &PEAKS };
        for peak in peaks {
            for (a, b) in &ends {
                let (dx, dy) = (b.0 - a.0, b.1 - a.1);
                let pull = (a.0 + dx * peak - dy * bend, a.1 + dy * peak + dx * bend);
                let curve = Curve(*a, pull, *b).trim(start, end);
                let count = hidden(&curve, best.1);
                if count < best.1 {
                    best = (curve, count);
                }
                if count == 0 {
                    return best;
                }
            }
        }
    }
    best
}

/// Lines between columns of cards, in cells too big to arrange.
fn between_columns(from: Frame, to: Frame, lane: usize) -> Geometry {
    let offset = f64::from(u32::try_from(lane).unwrap_or(0)) * 48.0;
    let left = |card: &Frame| (card.center.0 - card.half.0, card.center.1);
    let right = |card: &Frame| (card.center.0 + card.half.0, card.center.1);
    let apart = left(&to).0 - left(&from).0;
    if apart.abs() > 280.0 {
        let (start, end) = if apart > 0.0 {
            (right(&from), left(&to))
        } else {
            (left(&from), right(&to))
        };
        let middle = (
            f64::midpoint(start.0, end.0),
            f64::midpoint(start.1, end.1) - offset,
        );
        // Two halves, the second mirrored.
        let halves = [
            Curve(start, (middle.0, start.1 - offset), middle),
            Curve(middle, (middle.0, 2.0 * middle.1 - start.1 + offset), end),
        ];
        let path = format!(
            "M {} {} Q {} {} {} {} T {} {}",
            start.0,
            start.1,
            middle.0,
            start.1 - offset,
            middle.0,
            middle.1,
            end.0,
            end.1
        );
        Geometry::new(path, |u| {
            if u < 0.5 {
                halves[0].at(u * 2.0)
            } else {
                halves[1].at(u * 2.0 - 1.0)
            }
        })
    } else {
        let (start, end, route) = if apart.abs() < 100.0 {
            let (start, end) = (left(&from), left(&to));
            (start, end, start.0.min(end.0) - 140.0 - offset)
        } else {
            let (start, end) = (right(&from), right(&to));
            (start, end, start.0.max(end.0) + 140.0 + offset)
        };
        let path = format!(
            "M {} {} C {route} {}, {route} {}, {} {}",
            start.0, start.1, start.1, end.1, end.0, end.1
        );
        Geometry::new(path, |u| {
            // Both pull points share the route's x, and each its end's y.
            let (a, d) = ((1.0 - u).powi(3), u.powi(3));
            let (b, c) = (3.0 * (1.0 - u).powi(2) * u, 3.0 * (1.0 - u) * u * u);
            (
                a * start.0 + (b + c) * route + d * end.0,
                (a + b) * start.1 + (c + d) * end.1,
            )
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Lines other than those to Bitcoin that a card hides.
    pub(crate) fn hidden(
        nodes: &[CanvasNode],
        edges: &[Edge],
        positions: &Positions,
    ) -> Vec<String> {
        let boxes = nodes
            .iter()
            .map(|node| Frame::new(node, positions))
            .collect::<Vec<_>>();
        let find = |id: &str| nodes.iter().position(|n| n.id == id).unwrap();
        edges
            .iter()
            .filter(|edge| {
                let (from, to) = (find(&edge.from), find(&edge.to));
                let bitcoin = proofstorm_core::ComponentKind::Bitcoin;
                nodes[from].kind != bitcoin && nodes[to].kind != bitcoin && {
                    // Count what is behind a card, not what only passes close.
                    let (curve, _) = trace(&boxes, from, to, edge.lane);
                    (0..=64_u32).any(|step| {
                        let point = curve.at(f64::from(step) / 64.0);
                        boxes.iter().enumerate().any(|(index, card)| {
                            index != from && index != to && card.contains(point)
                        })
                    })
                }
            })
            .map(|edge| edge.id.clone())
            .collect()
    }
    fn card(x: f64, y: f64) -> Frame {
        Frame {
            center: (x, y),
            half: (130.0, 72.0),
            stacked: false,
        }
    }
    #[test]
    fn a_line_is_straight_when_clear_and_bends_around_a_card_in_the_way() {
        let mut boxes = vec![card(0.0, 0.0), card(900.0, 0.0)];
        let (curve, hidden) = trace(&boxes, 0, 1, 0);
        assert_eq!(hidden, 0);
        assert!((curve.0.0 - 130.0).abs() < 0.5 && (curve.2.0 - 770.0).abs() < 0.5);
        assert!(curve.at(0.5).1.abs() < 1e-6);
        boxes.push(card(450.0, 0.0));
        let (curve, hidden) = trace(&boxes, 0, 1, 0);
        assert_eq!(hidden, 0);
        assert!(curve.at(0.5).1.abs() > 72.0);
    }
    #[test]
    fn channels_between_the_same_cards_run_side_by_side() {
        let boxes = [card(0.0, 0.0), card(0.0, 400.0)];
        let middle = |lane| trace(&boxes, 0, 1, lane).0.at(0.5).0;
        let back = |lane| trace(&boxes, 1, 0, lane).0.at(0.5).0;
        assert!((middle(1) - middle(0)).abs() > 12.0);
        assert!((middle(2) - middle(1)).abs() > 24.0);
        // The direction of a line doesn't change its lane.
        assert!((middle(1) - back(1)).abs() < 1e-6);
    }
    #[test]
    fn a_line_never_runs_under_the_stack_it_leaves() {
        let mut stack = [card(0.0, 0.0), card(0.0, 160.0), card(0.0, 320.0)];
        for card in &mut stack {
            card.stacked = true;
        }
        for other in [card(0.0, -500.0), card(0.0, 900.0), card(700.0, 160.0)] {
            let frames = [stack[0], stack[1], stack[2], other];
            for nested in 0..3 {
                let (curve, hidden) = trace(&frames, nested, 3, 0);
                assert_eq!(hidden, 0, "{nested} to {:?}", other.center);
                for step in 1..32_u32 {
                    let point = curve.at(f64::from(step) / 32.0);
                    assert!(frames.iter().all(|card| !card.contains(point)));
                }
            }
        }
    }
    #[test]
    fn overlapping_cards_still_get_a_finite_line() {
        let boxes = [card(0.0, 0.0), card(0.0, 0.0)];
        let geometry = trace(&boxes, 0, 1, 0).0.geometry();
        assert!(!geometry.path.contains("NaN"), "{}", geometry.path);
    }
    #[test]
    fn the_steps_along_a_line_start_and_end_at_its_cards() {
        let boxes = [card(0.0, 0.0), card(900.0, 200.0)];
        for (line, from, to) in [
            (trace(&boxes, 0, 1, 0).0.geometry(), 0.0, 900.0),
            (between_columns(boxes[0], boxes[1], 1), 0.0, 900.0),
            (between_columns(boxes[0], card(0.0, 400.0), 0), 0.0, 0.0),
        ] {
            let (first, last) = (line.points[0], line.points[line.points.len() - 1]);
            assert!((first.0 - from).abs() <= 131.0 && (last.0 - to).abs() <= 131.0);
            assert!(line.path.starts_with(&format!("M {}", first.0.round())));
            // No step jumps: the pieces join up.
            assert!(
                line.points
                    .windows(2)
                    .all(|p| (p[1].0 - p[0].0).hypot(p[1].1 - p[0].1) < 160.0)
            );
        }
    }
    #[test]
    fn columns_keep_their_own_lines() {
        let a = between_columns(card(510.0, 112.0), card(510.0, 352.0), 0);
        let b = between_columns(card(510.0, 112.0), card(510.0, 352.0), 1);
        assert!((a.bounds.0 - b.bounds.0).abs() >= 36.0);
    }
}
