//! How a cell's cards hang together: the lines between them, and which card
//! each one depends on, walking outward from Bitcoin.
use crate::{
    canvas_model::{CanvasNode, is_leaf},
    relationships::{Edge, EdgeKind},
};
use proofstorm_core::ComponentKind;
use std::collections::{BTreeMap, BTreeSet};

/// How a line pulls on its two cards.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Pull {
    /// To Bitcoin. Weak, or every card would crowd around it.
    Chain,
    Channel,
    Backend,
    Holding,
    /// To a database or an identity provider.
    Service,
}
pub struct Card<'a> {
    pub node: &'a CanvasNode,
    pub size: (f64, f64),
}
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Line {
    pub from: usize,
    pub to: usize,
    pub pull: Pull,
}
impl Line {
    pub fn other(self, index: usize) -> usize {
        if self.from == index {
            self.to
        } else {
            self.from
        }
    }
}

/// Standalone cards, the lines between them, and which card each hangs off.
pub struct Web<'a> {
    pub cards: Vec<Card<'a>>,
    pub lines: Vec<Line>,
    pub parent: Vec<Option<usize>>,
    pub depth: Vec<usize>,
}
impl<'a> Web<'a> {
    pub fn new(nodes: &'a [CanvasNode], edges: &[Edge]) -> Self {
        let mut cards = nodes
            .iter()
            .filter(|n| n.parent.is_none())
            .map(|node| Card {
                node,
                size: node.footprint(),
            })
            .collect::<Vec<_>>();
        // Never let the order of a reply decide where things go.
        cards.sort_by(|a, b| a.node.id.cmp(&b.node.id));
        let roots = nodes
            .iter()
            .filter_map(|node| {
                let root = node.parent.as_ref().unwrap_or(&node.id);
                let index = cards.binary_search_by(|c| c.node.id.cmp(root)).ok()?;
                Some((node.id.as_str(), index))
            })
            .collect::<BTreeMap<_, _>>();
        let lines = edges
            .iter()
            .filter_map(|edge| {
                let from = *roots.get(edge.from.as_str())?;
                let to = *roots.get(edge.to.as_str())?;
                let kinds = [cards[from].node.kind, cards[to].node.kind];
                let pull = match edge.kind {
                    EdgeKind::Channel { .. } => Pull::Channel,
                    EdgeKind::Holding { .. } => Pull::Holding,
                    EdgeKind::BitcoinPeer => Pull::Chain,
                    EdgeKind::Declared if kinds.contains(&ComponentKind::Bitcoin) => Pull::Chain,
                    EdgeKind::Declared if kinds.iter().any(|kind| is_leaf(*kind)) => Pull::Service,
                    EdgeKind::Declared => Pull::Backend,
                };
                (from != to).then_some(Line { from, to, pull })
            })
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        let mut web = Self {
            parent: vec![None; cards.len()],
            depth: vec![usize::MAX; cards.len()],
            cards,
            lines,
        };
        web.walk();
        web
    }

    /// Walk out from Bitcoin so every card hangs off the one it depends on.
    /// Cards Bitcoin doesn't reach start from their best-connected one.
    fn walk(&mut self) {
        let mut found = (0..self.cards.len())
            .filter(|index| self.cards[*index].node.kind == ComponentKind::Bitcoin)
            .collect::<Vec<_>>();
        for index in &found {
            self.depth[*index] = 0;
        }
        let mut next = 0;
        loop {
            while next < found.len() {
                let index = found[next];
                next += 1;
                if is_leaf(self.cards[index].node.kind) {
                    continue;
                }
                let reached = self
                    .lines_at(index)
                    .filter(|line| line.pull != Pull::Channel)
                    .map(|line| line.other(index))
                    .collect::<Vec<_>>();
                for other in reached {
                    if self.depth[other] == usize::MAX {
                        self.depth[other] = self.depth[index] + 1;
                        self.parent[other] = Some(index);
                        found.push(other);
                    }
                }
            }
            let start = (0..self.cards.len())
                .filter(|index| self.depth[*index] == usize::MAX)
                .min_by_key(|index| {
                    let kind = self.cards[*index].node.kind;
                    (is_leaf(kind), usize::MAX - self.lines_at(*index).count())
                });
            let Some(start) = start else { return };
            self.depth[start] = 0;
            found.push(start);
        }
    }

    pub fn index(&self, id: &str) -> Option<usize> {
        self.cards
            .binary_search_by(|c| c.node.id.as_str().cmp(id))
            .ok()
    }
    pub fn lines_at(&self, index: usize) -> impl Iterator<Item = Line> {
        self.lines
            .iter()
            .copied()
            .filter(move |line| line.from == index || line.to == index)
    }
    pub fn children(&self, index: usize) -> Vec<usize> {
        (0..self.cards.len())
            .filter(|child| self.parent[*child] == Some(index))
            .collect()
    }
    /// Groups of cards that lines connect, biggest first.
    pub fn islands(&self) -> Vec<Vec<usize>> {
        let mut seen = vec![false; self.cards.len()];
        let mut islands = Vec::new();
        for start in 0..self.cards.len() {
            if seen[start] {
                continue;
            }
            seen[start] = true;
            let mut island = vec![start];
            let mut next = 0;
            while next < island.len() {
                for line in self.lines_at(island[next]) {
                    let other = line.other(island[next]);
                    if !seen[other] {
                        seen[other] = true;
                        island.push(other);
                    }
                }
                next += 1;
            }
            island.sort_unstable();
            islands.push(island);
        }
        islands.sort_by_key(|island| usize::MAX - island.len());
        islands
    }
}
