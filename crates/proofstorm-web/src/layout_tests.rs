use super::*;
use crate::{relationships::EdgeKind, routing::tests::hidden};

const SMALL: &str = include_str!("testdata/small.txt");
const MARKET: &str = include_str!("testdata/market.txt");
const SWARM: &str = include_str!("testdata/swarm.txt");

/// A card per line: its name, its kind and what it connects to. `~` marks a
/// channel and `*` ecash held at a mint.
fn cell(text: &str) -> (Vec<CanvasNode>, Vec<Edge>) {
    let mut nodes = Vec::new();
    let mut edges = Vec::new();
    for line in text.lines() {
        let mut words = line.split(' ');
        let id = words.next().unwrap();
        let kind = match words.next().unwrap() {
            "identity" => ComponentKind::IdentityProvider,
            kind => serde_json::from_value(kind.into()).unwrap(),
        };
        nodes.push(node(id, kind));
        for to in words {
            edges.push(match to.strip_suffix('~') {
                Some(to) => channel(id, to),
                None => match to.strip_suffix('*') {
                    Some(to) => edge(id, to, EdgeKind::Holding { sat: 5 }),
                    None => edge(id, to, EdgeKind::Declared),
                },
            });
        }
    }
    (nodes, edges)
}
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
fn nested(id: &str, owner: &str, kind: ComponentKind) -> CanvasNode {
    CanvasNode {
        parent: Some(owner.into()),
        ..node(id, kind)
    }
}
fn edge(from: &str, to: &str, kind: EdgeKind) -> Edge {
    Edge {
        id: format!("{from}:{to}"),
        from: from.into(),
        to: to.into(),
        kind,
        stale: false,
        lane: 0,
    }
}
fn channel(from: &str, to: &str) -> Edge {
    let kind = EdgeKind::Channel {
        capacity: 10,
        local: 5,
        remote: 5,
        active: true,
    };
    edge(from, to, kind)
}
fn overlaps(layout: &Layout, nodes: &[CanvasNode]) -> Vec<String> {
    let roots = nodes
        .iter()
        .filter(|n| n.parent.is_none())
        .collect::<Vec<_>>();
    let mut found = Vec::new();
    for (at, a) in roots.iter().enumerate() {
        for b in &roots[at + 1..] {
            let (p, q) = (layout.center(a), layout.center(b));
            let ((aw, ah), (bw, bh)) = (a.footprint(), b.footprint());
            if (p.0 - q.0).abs() < f64::midpoint(aw, bw)
                && (p.1 - q.1).abs() < f64::midpoint(ah, bh)
            {
                found.push(format!("{} on {}", a.id, b.id));
            }
        }
    }
    found
}
fn shown(nodes: &[CanvasNode], edges: &[Edge]) -> (Layout, Vec<CanvasNode>) {
    let mut layout = Layout::default();
    let nodes = layout.update(nodes.to_vec(), edges);
    (layout, nodes)
}

#[test]
fn cells_of_every_size_are_clear_to_read() {
    for (text, style, most) in [
        (SMALL, CardStyle::Full, 0),
        (MARKET, CardStyle::Compact, 2),
        (SWARM, CardStyle::Small, 11),
    ] {
        let (nodes, edges) = cell(text);
        let started = std::time::Instant::now();
        let (layout, styled) = shown(&nodes, &edges);
        let took = started.elapsed();
        assert_eq!(layout.style, style);
        assert!(overlaps(&layout, &styled).is_empty());
        let behind = hidden(&styled, &edges, &layout.positions);
        let (l, t, r, b) = canvas_model::bounds(&styled, &layout.positions);
        println!(
            "{style:?} {took:?} {:.0}x{:.0} hidden {behind:?}",
            r - l,
            b - t
        );
        assert!(behind.len() <= most, "{behind:?}");
        // The order of a reply never changes the picture.
        let (mut turned, mut lines) = (nodes.clone(), edges.clone());
        turned.reverse();
        lines.reverse();
        assert_eq!(shown(&turned, &lines).0, layout);
    }
}

#[test]
fn a_new_card_takes_a_free_spot_and_moves_no_other() {
    for text in [SMALL, MARKET, SWARM] {
        let (mut nodes, mut edges) = cell(text);
        let (mut layout, _) = shown(&nodes, &edges);
        let before = layout.positions.clone();
        let (near, far) = (nodes[1].id.clone(), nodes[2].id.clone());
        nodes.push(node("new-mint", ComponentKind::Mint));
        nodes.push(node("new-wallet", ComponentKind::Wallet));
        edges.push(edge("new-mint", &near, EdgeKind::Declared));
        edges.push(edge("new-wallet", "new-mint", EdgeKind::Holding { sat: 1 }));
        let styled = layout.update(nodes.clone(), &edges);
        for (id, position) in &before {
            assert_eq!(&layout.positions[id], position);
        }
        assert!(overlaps(&layout, &styled).is_empty());
        let center = |id: &str| layout.center(styled.iter().find(|n| n.id == id).unwrap());
        let distance = |a: &str, b: &str| {
            let (a, b) = (center(a), center(b));
            (a.0 - b.0).hypot(a.1 - b.1)
        };
        assert!(distance("new-mint", &near) < 700.0, "{near} {far}");
        // Nothing left to do: the next update changes nothing.
        let settled = layout.clone();
        layout.update(nodes, &edges);
        assert_eq!(layout, settled);
    }
}

#[test]
fn a_card_without_lines_moves_once_to_its_first_connection() {
    let (nodes, edges) = cell(MARKET);
    let holding = edges
        .iter()
        .position(|e| e.from == "ann" && e.to == "north-mint")
        .unwrap();
    let mut without = edges.clone();
    without.remove(holding);
    let (mut layout, _) = shown(&nodes, &without);
    assert_eq!(layout.loose, BTreeSet::from(["ann".to_owned()]));
    let before = layout.clone();

    // Unless the person already moved it.
    let mut dragged = before.clone();
    dragged.dragged.insert("ann".into());
    dragged.update(nodes.clone(), &edges);
    assert_eq!(dragged.positions, before.positions);

    let styled = layout.update(nodes.clone(), &edges);
    for (id, position) in &before.positions {
        assert_eq!(&layout.positions[id] == position, id != "ann", "{id}");
    }
    assert!(layout.loose.is_empty() && overlaps(&layout, &styled).is_empty());

    // Emptied and funded somewhere else, it stays: it already moved once.
    let moved = layout.positions.clone();
    layout.update(nodes.clone(), &without);
    without.push(edge("ann", "test-mint", EdgeKind::Holding { sat: 1 }));
    layout.update(nodes, &without);
    assert_eq!(layout.positions, moved);
}

#[test]
fn dragging_a_card_brings_what_depends_on_it_and_lands_clear() {
    let (nodes, edges) = cell(SMALL);
    let (layout, styled) = shown(&nodes, &edges);
    assert!(layout.followers("btc", &styled, &edges).is_empty());
    assert_eq!(
        layout.followers("cln", &styled, &edges),
        ["mint-cln", "wallet"]
    );

    for text in [SMALL, MARKET, SWARM] {
        let (nodes, edges) = cell(text);
        let (start, styled) = shown(&nodes, &edges);
        for (at, card) in styled.iter().enumerate() {
            let mut layout = start.clone();
            let followers = layout.followers(&card.id, &styled, &edges);
            let turn = number(at) * 2.4;
            let delta = (turn.cos() * 420.0, turn.sin() * 260.0);
            layout.drag(&card.id, &followers, delta, &styled);
            layout.drop_card(&card.id, &followers, &styled, &edges);
            assert!(layout.dragged.contains(&card.id));
            for pair in overlaps(&layout, &styled) {
                // Only the dragged card itself may be left on top of another.
                assert!(
                    pair.starts_with(&format!("{} on ", card.id))
                        || pair.ends_with(&format!(" on {}", card.id)),
                    "{pair} after dragging {}",
                    card.id
                );
            }
        }
    }
}

#[test]
fn separate_groups_and_cells_without_bitcoin_are_arranged_too() {
    let (mut nodes, mut edges) = cell(MARKET);
    for id in ["spare-1", "spare-2", "spare-3"] {
        nodes.push(node(id, ComponentKind::Wallet));
    }
    nodes.push(node("shell", ComponentKind::Workspace));
    nodes.push(node("fake-mint", ComponentKind::Mint));
    nodes.push(node("fake-wallet", ComponentKind::Wallet));
    edges.push(edge(
        "fake-wallet",
        "fake-mint",
        EdgeKind::Holding { sat: 9 },
    ));
    let (layout, styled) = shown(&nodes, &edges);
    assert!(overlaps(&layout, &styled).is_empty());
    assert_eq!(layout.loose.len(), 4);
    assert_eq!(
        layout.followers("fake-mint", &styled, &edges),
        ["fake-wallet"]
    );

    let ark = [
        node("ark", ComponentKind::ArkServer),
        node("mint", ComponentKind::Mint),
        node("wallet", ComponentKind::Wallet),
    ];
    let edges = [
        edge("mint", "ark", EdgeKind::Declared),
        edge("wallet", "mint", EdgeKind::Holding { sat: 9 }),
    ];
    let (layout, styled) = shown(&ark, &edges);
    assert!(overlaps(&layout, &styled).is_empty());
    assert!(shown(&[], &[]).0.positions.is_empty());
}

#[test]
fn nested_cards_keep_their_owner_clear_of_others() {
    let (mut nodes, edges) = cell(SMALL);
    let (mut layout, _) = shown(&nodes, &edges);
    let before = layout.positions.clone();
    nodes.push(nested("db", "mint-v2", ComponentKind::Database));
    nodes.push(nested("ldk", "mint-cln", ComponentKind::Lightning));
    let styled = layout.update(nodes.clone(), &edges);
    assert!(overlaps(&layout, &styled).is_empty());
    for id in ["btc", "cln", "lnd", "wallet"] {
        assert_eq!(layout.positions[id], before[id]);
    }
    let (fresh, styled) = shown(&nodes, &edges);
    assert!(overlaps(&fresh, &styled).is_empty());
    assert!(hidden(&styled, &edges, &fresh.positions).is_empty());
}

#[test]
fn a_growing_cell_shrinks_its_cards_in_place() {
    let (nodes, edges) = cell(MARKET);
    let few = nodes[..6].to_vec();
    let (mut layout, styled) = shown(&few, &edges);
    assert_eq!(layout.style, CardStyle::Full);
    let centers = styled.iter().map(|n| layout.center(n)).collect::<Vec<_>>();
    let styled = layout.update(nodes, &edges);
    assert_eq!(layout.style, CardStyle::Compact);
    assert!(overlaps(&layout, &styled).is_empty());
    for (node, center) in styled.iter().zip(&centers) {
        let now = layout.center(node);
        assert!((now.0 - center.0).abs() <= 1.0 && (now.1 - center.1).abs() <= 1.0);
    }
    // Fewer cards never grow back on their own.
    layout.update(few, &edges);
    assert_eq!(layout.style, CardStyle::Compact);
}

#[test]
fn cells_over_the_limit_keep_columns() {
    let nodes = (0..151)
        .map(|i| {
            let kind = [ComponentKind::Lightning, ComponentKind::Wallet][i % 2];
            node(&format!("card-{i}"), kind)
        })
        .collect::<Vec<_>>();
    let (mut layout, _) = shown(&nodes[..150], &[]);
    assert_eq!(layout.style, CardStyle::Small);
    let styled = layout.update(nodes, &[]);
    assert_eq!(layout.style, CardStyle::Columns);
    assert!(overlaps(&layout, &styled).is_empty());
    let columns = layout
        .positions
        .values()
        .map(|p| p.0.to_string())
        .collect::<BTreeSet<_>>();
    assert_eq!(columns.len(), 2);
}

#[test]
fn a_saved_layout_is_kept_and_broken_coordinates_are_replaced() {
    let (nodes, edges) = cell(SMALL);
    let (layout, _) = shown(&nodes, &edges);
    let saved = serde_json::to_string(&layout).unwrap();
    let mut restored = serde_json::from_str::<Layout>(&saved).unwrap();
    restored.update(nodes.clone(), &edges);
    assert_eq!(restored, layout);
    restored.positions.insert("lnd".into(), (f64::NAN, 0.0));
    let styled = restored.update(nodes, &edges);
    assert!(restored.positions["lnd"].0.is_finite());
    assert!(overlaps(&restored, &styled).is_empty());
}

#[test]
fn selecting_a_card_keeps_its_connections_bright() {
    let (mut nodes, edges) = cell(SMALL);
    nodes.push(nested("db", "mint-cln", ComponentKind::Database));
    let focus = Focus::new("db", &nodes, &edges).unwrap();
    for (id, bright) in [
        ("db", true),
        ("mint-cln", true),
        ("cln", true),
        ("lnd", false),
    ] {
        assert_eq!(focus.card(id), bright, "{id}");
    }
    let lit = edges.iter().filter(|e| focus.line(e)).count();
    assert_eq!(lit, 2);
    assert!(Focus::new("gone", &nodes, &edges).is_none());
}

#[test]
fn each_lightning_node_with_dependents_gets_an_outline() {
    let (nodes, edges) = cell(MARKET);
    let (layout, styled) = shown(&nodes, &edges);
    let outlines = territories(&styled, &edges, &layout);
    let named = outlines.keys().map(String::as_str).collect::<Vec<_>>();
    // `hub` has channels only.
    assert_eq!(named, ["alice", "bob", "carol", "dave"]);
    assert!(
        outlines
            .values()
            .all(|path| path.starts_with("M ") && path.ends_with(" Z"))
    );
    assert_eq!(
        outline(vec![
            (0.0, 0.0),
            (4.0, 0.0),
            (2.0, 1.0),
            (4.0, 4.0),
            (0.0, 4.0)
        ]),
        "M 0 0 L 4 0 L 4 4 L 0 4 Z"
    );
}
