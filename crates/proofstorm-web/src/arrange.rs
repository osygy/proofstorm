//! Finds a place for every card at once. Each group of connected cards fans out
//! in rings, lets its lines pull related cards together, and is then packed as
//! tightly as it can be without hiding lines behind cards.
use crate::{
    canvas_model::{self, CanvasNode, CardStyle, Positions},
    layout::Point,
    topology::{Line, Pull, Web},
};
use proofstorm_core::ComponentKind;
use std::f64::consts::PI;

/// The width of the usual canvas, as a multiple of its height.
const ASPECT: f64 = 2.2;

pub fn number(value: usize) -> f64 {
    f64::from(u32::try_from(value).unwrap_or(u32::MAX))
}

/// The center of every card in `web`.
pub fn arrange(web: &Web, style: CardStyle) -> Vec<Point> {
    let mut centers = vec![(0.0, 0.0); web.cards.len()];
    let islands = web
        .islands()
        .into_iter()
        .map(|members| {
            let island = Island::new(web, members, style);
            let points = island.solve();
            let extent = island.extent(&points);
            (island.members, points, extent)
        })
        .collect::<Vec<_>>();
    let gap = style.pick(110.0, 56.0, 34.0);
    let sizes = islands
        .iter()
        .map(|(_, _, (left, top, right, bottom))| (right - left + gap, bottom - top + gap))
        .collect::<Vec<_>>();
    for ((members, points, (left, top, ..)), corner) in islands.iter().zip(shelves(&sizes)) {
        for (member, (x, y)) in members.iter().zip(points) {
            centers[*member] = (x - left + corner.0, y - top + corner.1);
        }
    }
    centers
}

/// Put boxes side by side in centered rows, as close to the canvas shape as
/// their order allows. Returns each box's top left corner.
fn shelves(sizes: &[(f64, f64)]) -> Vec<Point> {
    let widest = sizes.iter().map(|s| s.0).fold(0.0, f64::max);
    let mut best = (f64::INFINITY, Vec::new());
    for step in 0..12_u32 {
        let limit = widest * (1.0 + f64::from(step) * 0.25);
        let mut rows = Vec::<(Vec<usize>, f64, f64)>::new();
        for (index, (width, height)) in sizes.iter().enumerate() {
            match rows.last_mut() {
                Some((row, used, tallest)) if *used + width <= limit + 0.5 => {
                    row.push(index);
                    *used += width;
                    *tallest = tallest.max(*height);
                }
                _ => rows.push((vec![index], *width, *height)),
            }
        }
        let width = rows.iter().map(|row| row.1).fold(0.0, f64::max);
        let height = rows.iter().map(|row| row.2).sum::<f64>();
        let score = width.max(height * ASPECT);
        if score < best.0 - 0.5 {
            let mut corners = vec![(0.0, 0.0); sizes.len()];
            let mut y = 0.0;
            for (row, used, tallest) in rows {
                let mut x = (width - used) / 2.0;
                for index in row {
                    corners[index] = (x, y);
                    x += sizes[index].0;
                }
                y += tallest;
            }
            best = (score, corners);
        }
    }
    best.1
}

/// One group of connected cards, solved on its own around (0, 0).
struct Island {
    members: Vec<usize>,
    style: CardStyle,
    sizes: Vec<(f64, f64)>,
    lines: Vec<Line>,
    parent: Vec<Option<usize>>,
    depth: Vec<usize>,
    bitcoin: Vec<usize>,
}
impl Island {
    fn new(web: &Web, members: Vec<usize>, style: CardStyle) -> Self {
        let local = |index: usize| members.binary_search(&index).ok();
        Self {
            style,
            sizes: members.iter().map(|m| web.cards[*m].size).collect(),
            lines: web
                .lines
                .iter()
                .filter_map(|line| {
                    Some(Line {
                        from: local(line.from)?,
                        to: local(line.to)?,
                        pull: line.pull,
                    })
                })
                .collect(),
            parent: members
                .iter()
                .map(|m| web.parent[*m].and_then(local))
                .collect(),
            depth: members.iter().map(|m| web.depth[*m]).collect(),
            bitcoin: (0..members.len())
                .filter(|i| web.cards[members[*i]].node.kind == ComponentKind::Bitcoin)
                .collect(),
            members,
        }
    }

    fn solve(&self) -> Vec<Point> {
        if self.members.len() == 1 {
            return vec![(0.0, 0.0)];
        }
        let seed = self.fan();
        // Where Bitcoin starts decides which side of a small cell it ends up on.
        let starts = if self.style == CardStyle::Full && !self.bitcoin.is_empty() {
            8
        } else {
            1
        };
        let mut best = (f64::INFINITY, seed.clone());
        for start in 0..starts {
            let mut points = seed.clone();
            if starts > 1 {
                let angle = f64::from(start) * PI / 4.0;
                for (rank, index) in self.bitcoin.iter().enumerate() {
                    points[*index] = (
                        angle.cos() * (613.0 + number(rank) * 292.0),
                        angle.sin() * (380.0 + number(rank) * 175.0),
                    );
                }
            }
            self.relax(&mut points);
            let (score, points) = self.tighten(&points);
            if score < best.0 - 1e-6 {
                best = (score, points);
            }
        }
        best.1
    }

    /// Rings around the cards everything else hangs off, each branch with an
    /// angle as wide as what it carries.
    fn fan(&self) -> Vec<Point> {
        let mut points = vec![(0.0, 0.0); self.sizes.len()];
        let pad = self.style.pick(88.0, 50.0, 23.0);
        let mut order = (0..self.sizes.len()).collect::<Vec<_>>();
        order.sort_by_key(|i| usize::MAX - self.depth[*i]);
        let mut weight = vec![0.0; self.sizes.len()];
        for index in order {
            let (width, height) = self.sizes[index];
            weight[index] = f64::max(weight[index], f64::midpoint(width, height) + pad);
            if let Some(parent) = self.parent[index] {
                weight[parent] += weight[index];
            }
        }
        let roots = (0..self.sizes.len())
            .filter(|i| self.parent[*i].is_none())
            .collect::<Vec<_>>();
        for (rank, root) in roots.iter().enumerate() {
            points[*root] = (
                0.0,
                (number(rank) - number(roots.len() - 1) / 2.0) * (self.sizes[*root].1 + pad),
            );
        }
        let first = self.ring(&roots);
        let total = first.iter().map(|i| weight[*i]).sum::<f64>();
        let deepest = self.depth.iter().copied().max().unwrap_or(0);
        let mut radius = vec![0.0; deepest + 1];
        for depth in 1..=deepest {
            let around = (0..self.sizes.len())
                .filter(|i| self.depth[*i] == depth)
                .map(|i| f64::midpoint(self.sizes[i].0, self.sizes[i].1) + pad * 0.6)
                .sum::<f64>()
                / (2.0 * PI);
            radius[depth] = f64::max(
                radius[depth - 1] + self.style.pick(190.0, 126.0, 85.0),
                around,
            );
        }
        let mut angle = -PI / 2.0 - 0.3;
        let mut wedges = Vec::new();
        for index in first {
            let share = 2.0 * PI * weight[index] / total;
            wedges.push((index, angle, share));
            angle += share;
        }
        while let Some((index, from, share)) = wedges.pop() {
            let middle = from + share / 2.0;
            let r = radius[self.depth[index]];
            points[index] = (middle.cos() * r * 1.62, middle.sin() * r * 0.86);
            let children = self.children(index);
            let carried = children.iter().map(|c| weight[*c]).sum::<f64>();
            let mut angle = from;
            for child in children {
                let part = share * weight[child] / carried;
                wedges.push((child, angle, part));
                angle += part;
            }
        }
        points
    }

    fn children(&self, index: usize) -> Vec<usize> {
        (0..self.sizes.len())
            .filter(|i| self.parent[*i] == Some(index))
            .collect()
    }

    /// The first ring, ordered so channels join neighbors where they can.
    fn ring(&self, roots: &[usize]) -> Vec<usize> {
        let mut ring = roots
            .iter()
            .flat_map(|root| self.children(*root))
            .collect::<Vec<_>>();
        let channels = self
            .lines
            .iter()
            .filter(|l| l.pull == Pull::Channel)
            .collect::<Vec<_>>();
        let mut place = vec![usize::MAX; self.sizes.len()];
        let mut cost = |ring: &[usize]| {
            for (at, index) in ring.iter().enumerate() {
                place[*index] = at;
            }
            channels
                .iter()
                .filter(|l| place[l.from] != usize::MAX && place[l.to] != usize::MAX)
                .map(|l| {
                    let apart = place[l.from].abs_diff(place[l.to]);
                    apart.min(ring.len() - apart)
                })
                .sum::<usize>()
        };
        let mut best = cost(&ring);
        for _ in 0..6 {
            let before = best;
            for a in 1..ring.len() {
                for b in a + 1..ring.len() {
                    ring.swap(a, b);
                    let next = cost(&ring);
                    if next < best {
                        best = next;
                    } else {
                        ring.swap(a, b);
                    }
                }
            }
            if best == before {
                break;
            }
        }
        ring
    }

    /// Cards push each other apart and lines pull them together until it calms.
    fn relax(&self, points: &mut [Point]) {
        const ROUNDS: u32 = 420;
        let reach = self.style.pick(277.0, 164.0, 91.0);
        let typical = self.style.pick(187.0, 105.0, 50.0);
        let full = self.style == CardStyle::Full;
        let bulk = self
            .sizes
            .iter()
            .map(|(width, height)| (width * height).sqrt())
            .collect::<Vec<_>>();
        for round in 0..ROUNDS {
            let cooling = 1.0 - f64::from(round) / f64::from(ROUNDS + 20);
            let mut forces = points
                .iter()
                .map(|(x, y)| (-x * 0.0055, -y * 0.016))
                .collect::<Vec<_>>();
            for a in 0..points.len() {
                for b in a + 1..points.len() {
                    let dx = (points[a].0 - points[b].0) * 0.72;
                    // The tiny lean separates cards that share a spot.
                    let dy = (points[a].1 - points[b].1) * 1.15 - number(b - a) * 0.0015;
                    let squared = dx * dx + dy * dy + 128.0;
                    let bulk = f64::midpoint(bulk[a], bulk[b]) / typical;
                    let push = reach * reach * 5.84 * bulk / (squared * squared.sqrt());
                    forces[a].0 += dx * push;
                    forces[a].1 += dy * push;
                    forces[b].0 -= dx * push;
                    forces[b].1 -= dy * push;
                }
            }
            for line in &self.lines {
                let (length, strength) = match line.pull {
                    Pull::Chain if full => (1.05, 0.07),
                    Pull::Chain => (1.5, 0.012),
                    Pull::Channel => (1.45, 0.05),
                    Pull::Backend => (0.95, 0.13),
                    Pull::Holding => (0.8, 0.08),
                    Pull::Service => (0.7, 0.16),
                };
                let dx = points[line.to].0 - points[line.from].0;
                let dy = points[line.to].1 - points[line.from].1;
                let distance = dx.hypot(dy).max(1.0);
                let pull = (distance - reach * length) * strength / distance;
                forces[line.from].0 += dx * pull;
                forces[line.from].1 += dy * pull;
                forces[line.to].0 -= dx * pull;
                forces[line.to].1 -= dy * pull;
            }
            for (point, force) in points.iter_mut().zip(forces) {
                let size = force.0.hypot(force.1).max(1e-9);
                let step = size.min(50.0 * cooling + 1.5) / size;
                point.0 += force.0 * step;
                point.1 += force.1 * step;
            }
        }
    }

    /// Try the shape at several densities and proportions, and keep the best.
    fn tighten(&self, shape: &[Point]) -> (f64, Vec<Point>) {
        let mut best = (f64::INFINITY, shape.to_vec());
        for step in 0..14_u32 {
            let scale = 1.25 - f64::from(step) * 0.07;
            for stretch in [1.0, 1.2, 1.45, 1.75] {
                let target = shape
                    .iter()
                    .map(|(x, y)| (x * scale * stretch, y * scale / f64::sqrt(stretch)))
                    .collect::<Vec<_>>();
                let mut points = target.clone();
                self.separate(&mut points);
                let score = self.score(&points, &target);
                if score < best.0 {
                    best = (score, points);
                }
            }
        }
        best
    }

    /// Push overlapping cards apart, along whichever way is shorter.
    fn separate(&self, points: &mut [Point]) {
        let margin = self.style.pick(82.0, 32.0, 17.0);
        for _ in 0..200 {
            let mut touched = false;
            for a in 0..points.len() {
                for b in a + 1..points.len() {
                    let dx = points[a].0 - points[b].0;
                    let dy = points[a].1 - points[b].1;
                    let over_x =
                        f64::midpoint(self.sizes[a].0, self.sizes[b].0) + margin - dx.abs();
                    let over_y =
                        f64::midpoint(self.sizes[a].1, self.sizes[b].1) + margin - dy.abs();
                    if over_x <= 0.0 || over_y <= 0.0 {
                        continue;
                    }
                    touched = true;
                    if over_x < over_y * 1.3 {
                        let push = if dx <= 0.0 { -0.26 } else { 0.26 } * over_x;
                        points[a].0 += push;
                        points[b].0 -= push;
                    } else {
                        let push = if dy <= 0.0 { -0.26 } else { 0.26 } * over_y;
                        points[a].1 += push;
                        points[b].1 -= push;
                    }
                }
            }
            if !touched {
                return;
            }
        }
    }

    /// Lower is better: small, close to the shape the lines asked for, with
    /// short lines that no card hides and that don't cross.
    fn score(&self, points: &[Point], target: &[Point]) -> f64 {
        let (left, top, right, bottom) = self.extent(points);
        let size = (right - left).max((bottom - top) * ASPECT);
        let moved = points
            .iter()
            .zip(target)
            .map(|(a, b)| (a.0 - b.0).hypot(a.1 - b.1))
            .sum::<f64>()
            / number(points.len());
        let mut hidden = 0.0;
        let mut length = 0.0;
        for line in &self.lines {
            let (a, b) = (points[line.from], points[line.to]);
            length += (a.0 - b.0).hypot((a.1 - b.1) * 1.5);
            let covered = (1..12_u32).any(|step| {
                let part = f64::from(step) / 12.0;
                let point = (a.0 + (b.0 - a.0) * part, a.1 + (b.1 - a.1) * part);
                points
                    .iter()
                    .zip(&self.sizes)
                    .enumerate()
                    .any(|(card, (center, size))| {
                        card != line.from
                            && card != line.to
                            && (point.0 - center.0).abs() < size.0 / 2.0 + 6.0
                            && (point.1 - center.1).abs() < size.1 / 2.0 + 6.0
                    })
            });
            if covered {
                hidden += if line.pull == Pull::Chain { 0.4 } else { 1.0 };
            }
        }
        let lines = number(self.lines.len());
        let crossings = if self.style == CardStyle::Full {
            0.12 * number(self.crossings(points))
        } else {
            0.0
        };
        size * (1.0 + moved / self.style.pick(380.0, 219.0, 131.0))
            * (1.0 + 1.1 * hidden / lines)
            * (0.5 + 1.6 * length / lines / size)
            * (1.0 + crossings)
    }

    fn crossings(&self, points: &[Point]) -> usize {
        let side =
            |a: Point, b: Point, p: Point| (b.0 - a.0) * (p.1 - a.1) - (b.1 - a.1) * (p.0 - a.0);
        let mut count = 0;
        for (at, first) in self.lines.iter().enumerate() {
            for second in &self.lines[at + 1..] {
                if [first.from, first.to]
                    .iter()
                    .any(|end| [second.from, second.to].contains(end))
                {
                    continue;
                }
                let (a, b) = (points[first.from], points[first.to]);
                let (c, d) = (points[second.from], points[second.to]);
                if side(a, b, c) * side(a, b, d) < 0.0 && side(c, d, a) * side(c, d, b) < 0.0 {
                    count += 1;
                }
            }
        }
        count
    }

    fn extent(&self, points: &[Point]) -> (f64, f64, f64, f64) {
        points.iter().zip(&self.sizes).fold(
            (
                f64::INFINITY,
                f64::INFINITY,
                f64::NEG_INFINITY,
                f64::NEG_INFINITY,
            ),
            |edge, ((x, y), (width, height))| {
                (
                    edge.0.min(x - width / 2.0),
                    edge.1.min(y - height / 2.0),
                    edge.2.max(x + width / 2.0),
                    edge.3.max(y + height / 2.0),
                )
            },
        )
    }
}

/// One column per kind, for cells with too many cards to arrange.
pub fn columns(nodes: &[CanvasNode], positions: &mut Positions) {
    let roots = nodes
        .iter()
        .filter(|n| n.parent.is_none())
        .collect::<Vec<_>>();
    for node in &roots {
        if positions.contains_key(&node.id) {
            continue;
        }
        let column = match node.kind {
            ComponentKind::Bitcoin | ComponentKind::IdentityProvider | ComponentKind::Database => 0,
            ComponentKind::Lightning
            | ComponentKind::ArkServer
            | ComponentKind::SparkServer
            | ComponentKind::PaymentProcessor
            | ComponentKind::Proxy => 1,
            ComponentKind::Mint | ComponentKind::Oracle => 2,
            ComponentKind::Wallet | ComponentKind::Workspace => 3,
        };
        let x = 40.0 + f64::from(column) * 340.0;
        let height = canvas_model::group_height(node);
        let mut y = 40.0;
        while roots.iter().any(|other| {
            positions.get(&other.id).is_some_and(|p| {
                (p.0 - x).abs() < other.width() + 48.0
                    && y < p.1 + canvas_model::group_height(other) + 44.0
                    && y + height + 44.0 > p.1
            })
        }) {
            y += 60.0;
        }
        positions.insert(node.id.clone(), (x, y));
    }
}
