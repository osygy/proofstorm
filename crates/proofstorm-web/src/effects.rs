//! Draws what happens on the canvas: a tag on every component an action runs
//! on, and one short-lived mark per measured change. CSS does the moving.
use crate::{
    arrange::number,
    canvas_model::{CanvasNode, Face, world_position},
    layout::{Focus, Layout},
    live::{self, Change, Line, Shape, State},
    relationships::{Edge, EdgeKind},
    routing::Geometry,
    watch::Watch,
};
use leptos::prelude::*;
use proofstorm_core::ComponentKind;
use std::collections::BTreeMap;

/// Drawn over the cards, so nothing covers a tag or a mark.
#[component]
pub fn Effects(
    watch: Watch,
    cards: RwSignal<Vec<CanvasNode>>,
    relationships: Memo<Vec<Edge>>,
    routes: Memo<BTreeMap<String, Geometry>>,
    layout: RwSignal<Layout>,
    focus: Memo<Option<Focus>>,
) -> impl IntoView {
    let on_canvas = move || {
        let ids = watch
            .actions
            .with(|a| a.keys().cloned().collect::<Vec<_>>());
        cards.with(|cards| {
            ids.into_iter()
                .filter(|id| cards.iter().any(|card| &card.id == id))
                .collect::<Vec<_>>()
        })
    };
    view! {
        <g class="effects" class:paused=move ||watch.paused.get()>
            <For each=on_canvas key=Clone::clone children=move |id| view!{<ActionTag id watch cards layout focus />} />
            <For each=move ||watch.effects.get() key=|effect|effect.id children=move |change| view!{<Mark change shown=watch.effects cards relationships routes layout focus />} />
        </g>
    }
}

/// A card's place: left, top, width and height.
fn place(card: &CanvasNode, layout: &Layout) -> (f64, f64, f64, f64) {
    let (x, y) = world_position(card, &layout.positions);
    (x, y, card.width(), card.height())
}

#[component]
fn ActionTag(
    id: String,
    watch: Watch,
    cards: RwSignal<Vec<CanvasNode>>,
    layout: RwSignal<Layout>,
    focus: Memo<Option<Focus>>,
) -> impl IntoView {
    let id = StoredValue::new(id);
    let card = Memo::new(move |_| {
        cards
            .with(|cards| {
                let card = cards.iter().find(|c| id.with_value(|id| &c.id == id))?;
                Some((layout.with(|layout| place(card, layout)), card.face()))
            })
            .unwrap_or(((0.0, 0.0, 0.0, 0.0), Face::Full))
    });
    let action = Memo::new(move |_| {
        watch
            .actions
            .with(|actions| id.with_value(|id| actions.get(id).cloned()))
    });
    let running = Memo::new(move |_| {
        action.with(|a| {
            a.as_ref()
                .is_some_and(|a| matches!(a.state, State::Running(_)))
        })
    });
    let dim = move || focus.with(|f| f.as_ref().is_some_and(|f| id.with_value(|id| !f.card(id))));
    let size = move || card.get().0;
    // The smallest cards have no room for a name, only for what went wrong.
    let tagged = move || card.get().1 != Face::Dot || !running.get();
    // Its width and height, and how far above its lower edge the text sits.
    let bar = move || match card.get().1 {
        Face::Full => (size().2, 24.0, 7.5),
        Face::Dot => (54.0, 18.0, 5.0),
        _ => (size().2, 18.0, 5.0),
    };
    // Room for the name, in letters, next to the timer.
    let text = move || {
        let (start, end) = action.get().map(|a| a.tag()).unwrap_or_default();
        if card.get().1 == Face::Dot {
            return (start, String::new());
        }
        let letter = if card.get().1 == Face::Full { 7.3 } else { 6.4 };
        let mut room = 0;
        let mut used = letter * number(end.chars().count() + 1);
        while used < bar().0 - 16.0 {
            used += letter;
            room += 1;
        }
        // A failure's name matters more than who caused it.
        if running.get() {
            (crate::graph::short(&start, room.max(4)), end)
        } else if room < start.chars().count() {
            (start, String::new())
        } else {
            (start, end)
        }
    };
    view! {
        <g class="action-mark" class:failed=move ||!running.get() class:dimmed=dim
            class:small=move ||card.get().1!=Face::Full
            transform=move ||{let p=size();format!("translate({} {})",p.0,p.1)}>
            <rect class="action-ring" pathLength="100" x="-3" y="-3" width=move ||size().2+6.0 height=move ||size().3+6.0 />
            <Show when=tagged>
                <g class="action-tag" transform=move ||format!("translate({} {})",(size().2-bar().0)/2.0,-bar().1-5.0)>
                    <title>{move ||action.with(|a|a.as_ref().map(|a|a.principal.clone()))}</title>
                    <rect width=move ||bar().0 height=move ||bar().1 />
                    <text x="8" y=move ||bar().1-bar().2>{move ||text().0}</text>
                    <text x=move ||bar().0-8.0 y=move ||bar().1-bar().2 text-anchor="end">{move ||text().1}</text>
                </g>
            </Show>
        </g>
    }
}

#[component]
fn Mark(
    change: Change,
    shown: RwSignal<Vec<Change>>,
    cards: RwSignal<Vec<CanvasNode>>,
    relationships: Memo<Vec<Edge>>,
    routes: Memo<BTreeMap<String, Geometry>>,
    layout: RwSignal<Layout>,
    focus: Memo<Option<Focus>>,
) -> impl IntoView {
    let Change {
        id,
        shape,
        label,
        changes,
    } = change;
    let ends = StoredValue::new(changes.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>());
    let dim = move || {
        focus.with(|focus| {
            focus
                .as_ref()
                .is_some_and(|f| ends.with_value(|ends| !ends.iter().all(|id| f.card(id))))
        })
    };
    let kind = shape.kind();
    let bitcoin = matches!(shape, Shape::Rings(_));
    let lightning = matches!(shape, Shape::Bolt(_));
    // Points from the side that lost to the side that gained.
    let along = move |line: Line| {
        Memo::new(move |_| {
            cards
                .with(|cards| {
                    let ends = (
                        card_of(&line.from, lightning, cards)?,
                        card_of(&line.to, lightning, cards)?,
                    );
                    let known = relationships.with(|edges| {
                        let edge = edges.iter().find(|edge| edge.id == line.edge)?;
                        let route = routes.with(|routes| routes.get(&edge.id).cloned())?;
                        Some((edge.from == ends.0.id, route.points))
                    });
                    Some(match known {
                        Some((true, steps)) => steps,
                        Some((false, mut steps)) => {
                            steps.reverse();
                            steps
                        }
                        None => layout.with(|layout| missing_line(ends, cards, layout)),
                    })
                })
                .unwrap_or_default()
        })
    };
    let drawing = match shape {
        Shape::Bolt(line) => {
            let steps = along(line);
            let strike = Memo::new(move |_| steps.with(|steps| live::bolt(steps, id)));
            view! {
                <path class="effect-line" d=move ||steps.with(|s|live::path(s.iter().copied())) />
                <path class="bolt-glow" pathLength="100" d=move ||strike.get() />
                <path class="bolt" pathLength="100" d=move ||strike.get() />
                <Amount steps label />
            }
            .into_any()
        }
        Shape::Ecash(line) => {
            let steps = along(line);
            let path = Memo::new(move |_| steps.with(|s| live::path(s.iter().copied())));
            view! {
                <path class="effect-line" d=move ||path.get() />
                {(0..7).map(|token|view!{<rect class="token" x="-4" y="-4" width="8" height="8" style=move ||format!("offset-path:path('{}');animation-delay:{}ms",path.get(),token*100) />}).collect_view()}
                <Amount steps label />
            }
            .into_any()
        }
        Shape::Rings(_) => ().into_any(),
    };
    let glows = changes
        .into_iter()
        .map(|(component, amount)| {
            // A payment passed along changes the same card twice.
            let on = component.clone();
            let row =
                Memo::new(move |_| shown.with(|shown| f64::from(live::earlier(shown, id, &on))));
            // An embedded node has a card of its own.
            let own = Memo::new(move |_| {
                cards.with(|cards| {
                    let card = card_of(&component, lightning, cards)?;
                    Some(layout.with(|layout| place(card, layout)))
                })
            });
            view! {
                {move ||own.get().map(|(x,y,width,height)|view!{
                    <g transform=format!("translate({x} {y})")>
                        <rect class="card-glow" width=width height=height />
                        {bitcoin.then(||view!{<rect class="block-ring" width=width height=height /><rect class="block-ring late" width=width height=height />})}
                        <text class="card-change" x=width/2.0 y=move ||height+17.0+row.get()*15.0 text-anchor="middle">{amount.clone()}</text>
                    </g>
                })}
            }
        })
        .collect_view();
    view! {<g class=format!("effect type-{kind}") class:dimmed=dim>{drawing}{glows}</g>}
}

/// The amount, next to the middle of its line: above, or beside a steep one.
#[component]
fn Amount(steps: Memo<Vec<(f64, f64)>>, label: String) -> impl IntoView {
    let place = move || {
        steps.with(|steps| {
            let (x, y) = *steps.get(steps.len() / 2)?;
            let (from, to) = (steps.first()?, steps.last()?);
            Some(if (to.1 - from.1).abs() > (to.0 - from.0).abs() * 0.6 {
                (x + 22.0, y + 5.0, "start")
            } else {
                (x, y - 18.0, "middle")
            })
        })
    };
    view! {
        {move ||place().map(|(x,y,anchor)|view!{<text class="effect-amount" x=x y=y text-anchor=anchor>{label.clone()}</text>})}
    }
}

fn card_of<'a>(
    component: &str,
    lightning: bool,
    cards: &'a [CanvasNode],
) -> Option<&'a CanvasNode> {
    cards
        .iter()
        .find(|card| card.owner == component && lightning && card.kind == ComponentKind::Lightning)
        .or_else(|| cards.iter().find(|card| card.id == component))
}

/// Where a line that is gone, or not there yet, would run.
fn missing_line(
    (from, to): (&CanvasNode, &CanvasNode),
    cards: &[CanvasNode],
    layout: &Layout,
) -> Vec<(f64, f64)> {
    let edge = Edge {
        id: String::new(),
        from: from.id.clone(),
        to: to.id.clone(),
        kind: EdgeKind::Declared,
        stale: false,
        lane: 0,
    };
    crate::routing::routes(cards, &[edge], &layout.positions)
        .into_values()
        .next()
        .map(|geometry| geometry.points)
        .unwrap_or_default()
}
