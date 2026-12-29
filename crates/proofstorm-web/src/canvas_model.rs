//! Stable canvas identities and geometry, independent of browser rendering.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
use proofstorm_core::{ComponentKind, LinkKind};
use proofstorm_view::{ComponentView, EnvironmentCell};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub type Positions = BTreeMap<String, (f64, f64)>;

/// How a cell's cards are drawn, by how many it has. Later styles fit more.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CardStyle {
    #[default]
    Full,
    Compact,
    Small,
    /// Too many to arrange by topology: full cards in one column per kind.
    Columns,
}
impl CardStyle {
    pub fn for_count(cards: usize) -> Self {
        match cards {
            0..=12 => Self::Full,
            13..=40 => Self::Compact,
            41..=150 => Self::Small,
            _ => Self::Columns,
        }
    }
    /// Pick this style's value: full (and columns), compact or small.
    pub fn pick<T>(self, full: T, compact: T, small: T) -> T {
        match self {
            Self::Full | Self::Columns => full,
            Self::Compact => compact,
            Self::Small => small,
        }
    }
}
/// What one card has room for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Face {
    /// Kind, name, build, reading and health.
    Full,
    /// Name, reading and build.
    Main,
    /// Name and reading.
    Chip,
    /// An icon. The name shows on hover, focus and selection.
    Dot,
}
#[derive(Clone, Debug, PartialEq)]
pub struct CanvasNode {
    pub id: String,
    pub owner: String,
    pub parent: Option<String>,
    pub name: String,
    /// The card's build line: `bitcoin-core 32.1`, or `bitcoin-core · shrincs-core` for a candidate.
    pub build: String,
    pub candidate: bool,
    pub kind: ComponentKind,
    pub children_height: f64,
    pub style: CardStyle,
}
/// Kinds that others only use. In the layout nothing hangs off them.
pub fn is_leaf(kind: ComponentKind) -> bool {
    matches!(
        kind,
        ComponentKind::Wallet
            | ComponentKind::Database
            | ComponentKind::IdentityProvider
            | ComponentKind::Oracle
            | ComponentKind::Workspace
    )
}
/// Track visible identities, independently of saved positions and live metrics.
#[derive(Clone, Default)]
pub struct CanvasInventory {
    cell: String,
    nodes: BTreeSet<String>,
}
impl CanvasInventory {
    pub fn observe(&mut self, cell: &str, nodes: &[CanvasNode]) -> bool {
        let current = nodes.iter().map(|n| n.id.clone()).collect::<BTreeSet<_>>();
        let added = self.cell == cell && current.difference(&self.nodes).next().is_some();
        cell.clone_into(&mut self.cell);
        self.nodes = current;
        added
    }
}
pub fn embedded_id(parent: &str, resource: &str) -> String {
    format!(
        "embedded:{}",
        serde_json::to_string(&(parent, resource)).unwrap_or_default()
    )
}
impl CanvasNode {
    pub fn is_embedded(&self) -> bool {
        self.id != self.owner
    }
    pub fn face(&self) -> Face {
        let nested = self.parent.is_some();
        let owner = self.children_height > 0.0;
        match self.style {
            CardStyle::Full | CardStyle::Columns => Face::Full,
            CardStyle::Compact if !nested && (owner || !is_leaf(self.kind)) => Face::Main,
            CardStyle::Compact => Face::Chip,
            CardStyle::Small if nested || owner || self.kind == ComponentKind::Mint => Face::Chip,
            CardStyle::Small if is_leaf(self.kind) => Face::Dot,
            CardStyle::Small => Face::Main,
        }
    }
    pub fn size(&self) -> (f64, f64) {
        let nested = self.parent.is_some();
        match (self.face(), self.style) {
            (Face::Full, _) if self.is_embedded() => (232.0, 88.0),
            (Face::Full, _) => (260.0, 144.0),
            (Face::Main, CardStyle::Small) => (164.0, 70.0),
            (Face::Main, _) => (198.0, 78.0),
            (Face::Chip, CardStyle::Small) if nested => (122.0, 40.0),
            (Face::Chip, CardStyle::Small) => (134.0, 44.0),
            (Face::Chip, _) if nested => (182.0, 44.0),
            (Face::Chip, _) => (140.0, 44.0),
            (Face::Dot, _) => (30.0, 30.0),
        }
    }
    pub fn height(&self) -> f64 {
        self.size().1
    }
    pub fn width(&self) -> f64 {
        self.size().0
    }
    /// Space between a card and what is nested under it.
    pub fn gap(&self) -> f64 {
        self.style.pick(20.0, 8.0, 6.0)
    }
    /// How far the outline around a card and its nested cards sticks out.
    pub fn outset(&self) -> f64 {
        if self.children_height > 0.0 {
            self.style.pick(12.0, 8.0, 6.0)
        } else {
            0.0
        }
    }
    /// Everything this card covers, including its nested cards.
    pub fn footprint(&self) -> (f64, f64) {
        let outset = 2.0 * self.outset();
        (self.width() + outset, group_height(self) + outset)
    }
    // Grouped workloads retain their component identity and their old standalone
    // position, but store their new relative position separately per parent.
    pub fn position_key(&self) -> String {
        match &self.parent {
            Some(parent) if !self.is_embedded() => format!(
                "resource:{}",
                serde_json::to_string(&(parent, &self.id)).unwrap_or_default()
            ),
            _ => self.id.clone(),
        }
    }
}
pub fn resource_parents(cell: &EnvironmentCell) -> BTreeMap<String, String> {
    cell.components
        .items
        .iter()
        .filter(|c| c.kind == ComponentKind::Database)
        .filter_map(|resource| {
            let consumers = cell
                .links
                .items
                .iter()
                .filter_map(|l| {
                    if l.to == resource.id {
                        Some(l.from.as_str())
                    } else if l.from == resource.id {
                        Some(l.to.as_str())
                    } else {
                        None
                    }
                })
                .collect::<BTreeSet<_>>();
            if consumers.len() != 1 {
                return None;
            }
            let parent = *consumers.first()?;
            let owner = cell.components.items.iter().find(|c| c.id == parent)?;
            if owner.kind == ComponentKind::Database
                || resource
                    .details
                    .as_ref()
                    .is_some_and(|d| !d.embedded.is_empty())
                || !cell.links.items.iter().any(|l| {
                    l.kind == LinkKind::DatabaseBackend && l.from == parent && l.to == resource.id
                })
            {
                return None;
            }
            Some((resource.id.clone(), parent.to_owned()))
        })
        .collect()
}
pub fn nodes(cell: &EnvironmentCell) -> Vec<CanvasNode> {
    let parents = resource_parents(cell);
    let mut nodes = cell
        .components
        .items
        .iter()
        .flat_map(|component| {
            let embedded = component
                .details
                .as_ref()
                .map(|d| d.embedded.as_slice())
                .unwrap_or_default();
            let mut result = vec![CanvasNode {
                id: component.id.clone(),
                owner: component.id.clone(),
                parent: parents.get(&component.id).cloned(),
                name: component.id.clone(),
                build: build_label(component),
                candidate: component
                    .details
                    .as_ref()
                    .is_some_and(|d| d.candidate.is_some()),
                kind: component.kind,
                children_height: 0.0,
                style: CardStyle::Full,
            }];
            result.extend(embedded.iter().map(|resource| CanvasNode {
                id: embedded_id(&component.id, &resource.id),
                owner: component.id.clone(),
                parent: Some(component.id.clone()),
                name: resource.name.clone(),
                build: resource.id.clone(),
                candidate: false,
                kind: resource.kind,
                children_height: 0.0,
                style: CardStyle::Full,
            }));
            result
        })
        .collect::<Vec<_>>();
    restyle(&mut nodes, CardStyle::Full);
    // Paint wrappers before their children, even when a database precedes its
    // consumer in the API response.
    nodes.sort_by_key(|node| (node.parent.is_some(), !node.is_embedded()));
    nodes
}
/// Draw `nodes` in `style`, which decides every card's size.
pub fn restyle(nodes: &mut [CanvasNode], style: CardStyle) {
    let mut heights = BTreeMap::<String, f64>::new();
    for node in nodes.iter_mut() {
        node.style = style;
        if let Some(parent) = &node.parent {
            *heights.entry(parent.clone()).or_default() += node.height() + node.gap();
        }
    }
    for node in nodes {
        node.children_height = heights.get(&node.id).copied().unwrap_or_default();
    }
}
pub fn selected_owner<'a>(cell: &'a EnvironmentCell, id: &str) -> Option<&'a ComponentView> {
    cell.components.items.iter().find(|c| {
        c.id == id
            || c.details
                .as_ref()
                .is_some_and(|d| d.embedded.iter().any(|e| embedded_id(&c.id, &e.id) == id))
    })
}
pub fn group_height(node: &CanvasNode) -> f64 {
    let gap = if node.children_height > 0.0 {
        node.gap()
    } else {
        0.0
    };
    node.height() + node.children_height + gap
}
pub fn world_position(node: &CanvasNode, positions: &Positions) -> (f64, f64) {
    let local = positions
        .get(&node.position_key())
        .copied()
        .unwrap_or_default();
    node.parent.as_ref().map_or(local, |parent| {
        let parent = positions.get(parent).copied().unwrap_or_default();
        (parent.0 + local.0, parent.1 + local.1)
    })
}
/// Stack nested cards under their owner, keeping the ones already placed.
pub fn place_nested(nodes: &[CanvasNode], positions: &mut Positions) {
    let mut offsets = BTreeMap::<&str, f64>::new();
    for node in nodes {
        let Some(owner) = owner(node, nodes) else {
            continue;
        };
        let offset = offsets
            .entry(&owner.id)
            .or_insert(owner.height() + owner.gap());
        let stacked = ((owner.width() - node.width()) / 2.0, *offset);
        let position = positions.entry(node.position_key()).or_insert(stacked);
        *position = inside(node, owner, *position);
        *offset += node.height() + owner.gap();
    }
}
fn owner<'a>(node: &CanvasNode, nodes: &'a [CanvasNode]) -> Option<&'a CanvasNode> {
    let id = node.parent.as_ref()?;
    nodes.iter().find(|n| &n.id == id)
}
/// Keep a nested card within its owner's outline.
fn inside(node: &CanvasNode, owner: &CanvasNode, position: (f64, f64)) -> (f64, f64) {
    (
        position
            .0
            .clamp(0.0, (owner.width() - node.width()).max(0.0)),
        position.1.clamp(
            owner.height() + owner.gap() / 2.0,
            group_height(owner) - node.height(),
        ),
    )
}
pub fn move_node(
    node: &CanvasNode,
    nodes: &[CanvasNode],
    positions: &mut Positions,
    delta: (f64, f64),
) {
    let key = node.position_key();
    let previous = positions.get(&key).copied().unwrap_or_default();
    let mut next = (previous.0 + delta.0, previous.1 + delta.1);
    if let Some(owner) = owner(node, nodes) {
        next = inside(node, owner, next);
    }
    positions.insert(key, next);
}
/// Left, top, right and bottom of every card, or an empty canvas.
pub fn bounds(nodes: &[CanvasNode], positions: &Positions) -> (f64, f64, f64, f64) {
    nodes
        .iter()
        .filter(|n| n.parent.is_none())
        .map(|node| {
            let (x, y) = world_position(node, positions);
            let outset = node.outset();
            let (width, height) = node.footprint();
            (
                x - outset,
                y - outset,
                x - outset + width,
                y - outset + height,
            )
        })
        .reduce(|a, b| (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3)))
        .unwrap_or((0.0, 0.0, 900.0, 500.0))
}
// Keep saved implementation IDs intact while presenting their current names.
/// The implementation and what runs: the resolved version, or the candidate's
/// name, which says more than `candidate-…` does.
pub fn build_label(component: &ComponentView) -> String {
    let implementation = implementation_label(&component.implementation);
    match component.details.as_ref() {
        Some(details) => details.candidate.as_ref().map_or_else(
            || format!("{implementation} {}", details.resolved_version),
            |candidate| format!("{implementation} · {}", candidate.id),
        ),
        None => component.version.as_ref().map_or_else(
            || implementation.to_owned(),
            |version| format!("{implementation} {version}"),
        ),
    }
}

pub fn implementation_label(implementation: &str) -> &str {
    match implementation {
        "workspace" => "Workspace",
        _ => implementation,
    }
}

pub fn appearance(kind: ComponentKind) -> (&'static str, &'static str, &'static str) {
    match kind {
        ComponentKind::Bitcoin => (
            "bitcoin",
            "Bitcoin",
            "M4 7 12 3 20 7 12 11Z M4 7v10l8 4 8-4V7 M12 11v10",
        ),
        ComponentKind::Lightning => ("lightning", "Lightning", "m13 2-9 12h7l-1 8 10-12h-7Z"),
        ComponentKind::ArkServer => (
            "ark",
            "Ark server",
            "M3 18h18 M5 18V9l7-6 7 6v9 M9 18v-6h6v6",
        ),
        ComponentKind::SparkServer => (
            "spark",
            "Spark server",
            "M12 2v6 M12 16v6 M2 12h6 M16 12h6 M5 5l4 4 M15 15l4 4 M5 19l4-4 M15 9l4-4",
        ),
        ComponentKind::PaymentProcessor => (
            "processor",
            "Payment processor",
            "M3 5h18v14H3Z M7 9h10 M7 15h10 M12 9v6",
        ),
        ComponentKind::Mint => (
            "mint",
            "Mint",
            "M4 6c0-4 16-4 16 0s-16 4-16 0v6c0 4 16 4 16 0V6 M4 12v6c0 4 16 4 16 0v-6",
        ),
        ComponentKind::Wallet => (
            "wallet",
            "Wallet",
            "M3 6h18v15H3Z M3 6V3h15v3 M15 11h6v5h-6Z",
        ),
        ComponentKind::IdentityProvider => (
            "identity",
            "Identity / OIDC",
            "M12 2 3 6v6c0 5 9 10 9 10s9-5 9-10V6Z m-4 10 3 3 5-6",
        ),
        ComponentKind::Database => (
            "database",
            "Database",
            "M4 5c0-4 16-4 16 0s-16 4-16 0v14c0 4 16 4 16 0V5 M4 12c0 4 16 4 16 0",
        ),
        ComponentKind::Proxy => (
            "proxy",
            "Proxy",
            "M2 7h18m-4-4 4 4-4 4 M22 17H4m4-4-4 4 4 4",
        ),
        ComponentKind::Oracle => (
            "oracle",
            "Oracle",
            "M2 12s4-8 10-8 10 8 10 8-4 8-10 8S2 12 2 12Z M9 12a3 3 0 1 0 6 0a3 3 0 1 0-6 0",
        ),
        ComponentKind::Workspace => (
            "workspace",
            "Workspace",
            "M3 4h18v16H3Z M6 8l4 4-4 4 M13 16h5",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn node(id: &str, kind: ComponentKind) -> CanvasNode {
        CanvasNode {
            id: id.into(),
            owner: id.into(),
            parent: None,
            name: id.into(),
            build: id.into(),
            candidate: false,
            kind,
            children_height: 0.0,
            style: CardStyle::Full,
        }
    }
    #[test]
    fn parent_moves_children_and_embedded_moves_remain_inside_group() {
        let mut parent = node("mint", ComponentKind::Mint);
        parent.children_height = 108.0;
        let mut child = node(&embedded_id("mint", "ldk-node"), ComponentKind::Lightning);
        child.parent = Some("mint".into());
        child.owner = "mint".into();
        let items = vec![parent, child];
        let mut p = Positions::new();
        place_nested(&items, &mut p);
        let before = world_position(&items[1], &p);
        move_node(&items[0], &items, &mut p, (100.0, -50.0));
        assert_eq!(
            world_position(&items[1], &p),
            (before.0 + 100.0, before.1 - 50.0)
        );
        move_node(&items[1], &items, &mut p, (10000.0, -10000.0));
        assert_eq!(p[&items[1].id], (28.0, 154.0));
        assert_ne!(embedded_id("a::b", "c"), embedded_id("a", "b::c"));
    }
    fn resource_cell(shared: bool) -> EnvironmentCell {
        use serde_json::json;
        let component = |id, kind| json!({"id":id,"kind":kind,"implementation":"test","conditions":[],"endpoints":[]});
        let mut mint = component("mint", "mint");
        mint["details"] = json!({"resolved_version":"1", "image":"test", "adapter_version":"1",
            "embedded":[{"id":"bdk", "name":"BDK wallet", "kind":"wallet"}]});
        let mut links = vec![
            json!({"id":"db", "from":"mint", "to":"db", "kind":"database_backend"}),
            json!({"id":"cache", "from":"mint", "to":"cache", "kind":"database_backend"}),
        ];
        if shared {
            links
                .push(json!({"id":"shared", "from":"other", "to":"db", "kind":"database_backend"}));
        }
        serde_json::from_value(json!({"id":"cell", "journal_read_at_unix":10,
            "runtime":{"state":"available","fetched_at_unix":10},
            "components":{"items":[component("db","database"), mint, component("cache","database"), component("other","mint")]},
            "links":{"items":links}, "agents":{"items":[]}, "activity":{"items":[]}})).unwrap()
    }
    #[test]
    fn dedicated_databases_share_the_wrapper_but_keep_their_own_identity() {
        let cell = resource_cell(false);
        let items = nodes(&cell);
        let db = items.iter().find(|n| n.id == "db").unwrap();
        let mint = items.iter().find(|n| n.id == "mint").unwrap();
        assert_eq!(db.parent.as_deref(), Some("mint"));
        assert_eq!(db.owner, "db");
        assert!(!db.is_embedded());
        assert_eq!(selected_owner(&cell, "db").unwrap().id, "db");
        assert!((group_height(mint) - 600.0).abs() < f64::EPSILON);
        assert!(
            items.iter().position(|n| n.id == "mint") < items.iter().position(|n| n.id == "db")
        );
        assert!(crate::relationships::edges(&cell, None, 0).is_empty());

        let embedded = embedded_id("mint", "bdk");
        let mut p = Positions::from([
            ("db".into(), (1400.0, 800.0)),
            (embedded.clone(), (14.0, 164.0)),
        ]);
        place_nested(&items, &mut p);
        assert_eq!(p[&embedded], (14.0, 164.0));
        assert_eq!(p[&db.position_key()], (0.0, 272.0));
        assert_eq!(p["db"], (1400.0, 800.0));
        let before = world_position(db, &p);
        move_node(mint, &items, &mut p, (100.0, 50.0));
        assert_eq!(world_position(db, &p), (before.0 + 100.0, before.1 + 50.0));
        move_node(db, &items, &mut p, (10000.0, 10000.0));
        assert_eq!(p[&db.position_key()], (0.0, 456.0));
        let mut restored = p.clone();
        place_nested(&items, &mut restored);
        assert_eq!(restored, p);
    }
    #[test]
    fn shared_or_unowned_databases_stay_standalone() {
        let mut cell = resource_cell(true);
        let items = nodes(&cell);
        assert!(
            items
                .iter()
                .find(|n| n.id == "db")
                .unwrap()
                .parent
                .is_none()
        );
        assert_eq!(crate::relationships::edges(&cell, None, 0).len(), 2);
        cell.links.items.clear();
        assert!(
            nodes(&cell)
                .iter()
                .filter(|n| n.kind == ComponentKind::Database)
                .all(|n| n.parent.is_none())
        );
    }
    #[test]
    fn nested_cards_fit_inside_their_owner_in_every_style() {
        for style in [CardStyle::Full, CardStyle::Compact, CardStyle::Small] {
            let mut items = nodes(&resource_cell(false));
            restyle(&mut items, style);
            let mut p = Positions::new();
            place_nested(&items, &mut p);
            let mint = items.iter().find(|n| n.id == "mint").unwrap();
            let mut last = mint.height();
            for child in items.iter().filter(|n| n.parent.is_some()) {
                let (x, y) = p[&child.position_key()];
                assert!(x >= 0.0 && x + child.width() <= mint.width());
                assert!(y >= last && y + child.height() <= group_height(mint));
                last = y + child.height();
            }
        }
    }
    #[test]
    fn refit_detects_additions_without_reacting_to_updates_removals_or_cell_switches() {
        let mut inventory = CanvasInventory::default();
        let mut items = vec![node("bitcoin", ComponentKind::Bitcoin)];
        assert!(!inventory.observe("cell:one", &items));
        items[0].name = "Updated name".into();
        assert!(!inventory.observe("cell:one", &items));
        items.push(node("mint", ComponentKind::Mint));
        assert!(inventory.observe("cell:one", &items));
        items.reverse();
        assert!(!inventory.observe("cell:one", &items));
        items.push(node(
            &embedded_id("mint", "ldk-node"),
            ComponentKind::Lightning,
        ));
        assert!(inventory.observe("cell:one", &items));
        let embedded = items.pop().unwrap();
        assert!(!inventory.observe("cell:one", &items));
        items.push(embedded);
        assert!(inventory.observe("cell:one", &items));
        assert!(!inventory.observe("cell:two", &items));
        assert!(!inventory.observe("cell:two", &items));
    }
}
