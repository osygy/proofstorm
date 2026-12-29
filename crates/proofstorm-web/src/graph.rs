use crate::{
    canvas_model::{self, CanvasNode, Face},
    layout::{self, Focus, Layout},
    model::health,
    readings::Reading,
    relationships::Edge,
    system::NodeBalance,
    watch::{Scene, Watch},
};
use leptos::prelude::*;
use proofstorm_view::EnvironmentCell;
use std::{collections::BTreeMap, time::Duration};
use wasm_bindgen::JsCast;

/// How long a new canvas waits for balances, whose lines shape the layout.
const FIRST_BALANCES: Duration = Duration::from_secs(1);
/// Space around the cell when it is fitted.
const MARGIN: f64 = 36.0;

#[derive(Clone)]
struct Drag {
    node: Option<String>,
    /// What moves along with the node.
    followers: Vec<String>,
    last: (i32, i32),
    start: (i32, i32),
    moved: bool,
}

fn saved_layout(key: &str) -> Option<Layout> {
    serde_json::from_str(&crate::browser::saved(key)?).ok()
}
fn save_layout(key: &str, layout: &Layout) -> Option<()> {
    crate::browser::save(key, &serde_json::to_string(layout).ok()?)
}

#[component]
#[allow(
    clippy::too_many_lines,
    reason = "canvas owns pointer gestures and persistence"
)]
pub fn Graph(
    scene: Scene,
    watch: Watch,
    selected: RwSignal<String>,
    zoom: RwSignal<f64>,
    pan: RwSignal<(f64, f64)>,
) -> impl IntoView {
    let Scene {
        cell,
        telemetry,
        nodes,
        relationships,
        focus,
    } = scene;
    let readings = Memo::new(move |_| {
        let now = crate::freshness::now();
        cell.with(|cell| {
            let Some(cell) = cell else {
                return BTreeMap::new();
            };
            telemetry.with(|system| {
                let usage = system.as_ref().and_then(|system| system.cell(&cell.id));
                let components = cell.components.items.iter();
                crate::readings::readings(components.map(|c| (c.id.as_str(), c.kind)), usage, now)
            })
        })
    });
    let layout = RwSignal::new(Layout::default());
    // The nodes at the size the layout draws them. Empty until it is ready.
    let cards = RwSignal::new(Vec::<CanvasNode>::new());
    // Working out where lines run is slow in a big cell, and amounts don't
    // matter for it.
    let wiring = Memo::new(move |_| {
        relationships.with(|edges| edges.iter().map(Edge::bare).collect::<Vec<_>>())
    });
    let routes = Memo::new(move |_| {
        cards.with(|cards| {
            wiring.with(|edges| {
                layout.with(|layout| crate::routing::routes(cards, edges, &layout.positions))
            })
        })
    });
    let territories = Memo::new(move |_| {
        cards.with(|cards| {
            wiring.with(|edges| layout.with(|layout| layout::territories(cards, edges, layout)))
        })
    });
    let camera = RwSignal::new((0.0, 0.0, 900.0, 500.0));
    let interacted = RwSignal::new(false);
    let fitted_observations = RwSignal::new(false);
    let storage_key = RwSignal::new(String::new());
    // The cell whose wait for first balances is over.
    let waited = RwSignal::new(String::new());
    let save_error = RwSignal::new(false);
    let drag = RwSignal::new(None::<Drag>);
    let suppress_click = RwSignal::new(false);
    let inventory = StoredValue::new(canvas_model::CanvasInventory::default());
    let pending_fit = StoredValue::new(false);
    let dragging = Memo::new(move |_| drag.with(Option::is_some));
    let fit = move || {
        let edge = |a: (f64, f64, f64, f64), b: (f64, f64, f64, f64)| {
            (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3))
        };
        let cell = cards.with_untracked(|cards| {
            layout.with_untracked(|layout| canvas_model::bounds(cards, &layout.positions))
        });
        let (left, top, right, bottom) = routes
            .with_untracked(|routes| routes.values().fold(cell, |all, r| edge(all, r.bounds)));
        // Keep a cell of one or two cards from filling the canvas.
        let width = (right - left + 2.0 * MARGIN).max(700.0);
        let height = (bottom - top + 2.0 * MARGIN).max(320.0);
        camera.set((
            f64::midpoint(left, right) - width / 2.0,
            f64::midpoint(top, bottom) - height / 2.0,
            width,
            height,
        ));
        zoom.set(1.0);
        pan.set((0.0, 0.0));
    };
    let save = move || {
        let saved = storage_key
            .with_untracked(|key| layout.with_untracked(|layout| save_layout(key, layout)));
        save_error.set(saved.is_none());
    };
    // Place whatever has no place yet, and save it if anything changed.
    let update = move || {
        let mut next = layout.get_untracked();
        let styled =
            relationships.with_untracked(|edges| next.update(nodes.get_untracked(), edges));
        if styled != cards.get_untracked() {
            cards.set(styled);
        }
        if next != layout.get_untracked() {
            layout.set(next);
            save();
        }
    };
    Effect::new(move |_| {
        let Some(cell) = cell.get() else {
            return;
        };
        let current = nodes.get();
        relationships.track();
        let sampled = telemetry.with(|system| {
            system.as_ref().is_some_and(|s| {
                s.cells
                    .iter()
                    .any(|u| cell.layout_id.as_deref() == Some(u.incarnation.as_str()))
            })
        });
        let key = format!(
            "proofstorm.canvas.v2:{}",
            cell.layout_id.as_deref().unwrap_or(&cell.id)
        );
        let changed = key != storage_key.get_untracked();
        if changed {
            storage_key.set(key.clone());
            cards.set(Vec::new());
            layout.set(saved_layout(&key).unwrap_or_default());
            interacted.set(false);
            fitted_observations.set(false);
            drag.set(None);
        }
        let is_new = layout.with_untracked(|layout| layout.positions.is_empty());
        if is_new && !sampled && !current.is_empty() && waited.get() != key {
            if changed {
                set_timeout(move || waited.set(key), FIRST_BALANCES);
            }
            return;
        }
        // A line that wasn't there yet must not move or save anything.
        if dragging.get() || watch.replaying.get() {
            return;
        }
        let was_empty = cards.with_untracked(Vec::is_empty);
        update();
        let mut previous = inventory.get_value();
        if previous.observe(&key, &current) || was_empty {
            pending_fit.set_value(true);
        }
        inventory.set_value(previous);
        if pending_fit.get_value() {
            pending_fit.set_value(false);
            fitted_observations.set(sampled);
            fit();
        } else if sampled && !fitted_observations.get_untracked() {
            fitted_observations.set(true);
            if !interacted.get_untracked() {
                fit();
            }
        }
    });
    let finish = move |select: bool| {
        let Some(state) = drag.get_untracked() else {
            return;
        };
        suppress_click.set(state.moved);
        match (state.node, state.moved) {
            (Some(id), true) => {
                cards.with_untracked(|cards| {
                    relationships.with_untracked(|edges| {
                        layout.update(|l| l.drop_card(&id, &state.followers, cards, edges));
                    });
                });
                save();
            }
            (Some(id), false) if select => selected.set(id),
            // A click on the canvas itself.
            (None, false) if select => selected.set(String::new()),
            _ => {}
        }
        drag.set(None);
    };
    let followers = move |id: &str| {
        cards.with_untracked(|cards| {
            relationships.with_untracked(|edges| {
                layout.with_untracked(|layout| layout.followers(id, cards, edges))
            })
        })
    };
    view! {
        <div class=move ||format!("graph cards-{}{}",layout.with(|l|l.style.pick("full","compact","small")),if dragging.get(){" dragging"}else{""})>
            <svg viewBox=move ||{let (x,y,w,h)=camera.get();format!("{x} {y} {w} {h}")} aria-label="Cell component topology" role="group"
                {..crate::canvas_input::handlers(zoom, pan, camera, interacted, dragging)}
                on:pointerdown=move |event| {
                    if event.button()!=0{return;}
                    interacted.set(true);
                    let node=event.target().and_then(|t|t.dyn_into::<web_sys::Element>().ok()).and_then(|e|e.closest("[data-node-id]").ok().flatten()).and_then(|e|e.get_attribute("data-node-id"));
                    let point=(event.client_x(),event.client_y());
                    suppress_click.set(false);drag.set(Some(Drag{node,followers:Vec::new(),last:point,start:point,moved:false}));
                    if let Some(svg)=event.current_target().and_then(|t|t.dyn_into::<web_sys::Element>().ok()){let _=svg.set_pointer_capture(event.pointer_id());}
                }
                on:pointermove=move |event| {
                    let Some(mut state)=drag.get_untracked() else{return;};
                    let point=(event.client_x(),event.client_y());
                    if !state.moved && (point.0-state.start.0).abs()+(point.1-state.start.1).abs()<4{return;}
                    if !state.moved {
                        state.moved=true;
                        if let Some(id)=&state.node {state.followers=followers(id);}
                    }
                    let (_,_,w,h)=camera.get_untracked();
                    let scale=event.current_target().and_then(|t|t.dyn_into::<web_sys::Element>().ok()).map_or(1.0,|e|(w/f64::from(e.client_width().max(1))).max(h/f64::from(e.client_height().max(1))));
                    let delta=(f64::from(point.0-state.last.0)*scale,f64::from(point.1-state.last.1)*scale);
                    if let Some(id)=&state.node {
                        let z=zoom.get_untracked();
                        cards.with_untracked(|cards|layout.update(|l|l.drag(id,&state.followers,(delta.0/z,delta.1/z),cards)));
                    }else{pan.update(|p|{p.0+=delta.0;p.1+=delta.1;});}
                    state.last=point;drag.set(Some(state));
                }
                on:pointerup=move |event| {
                    finish(true);
                    if let Some(svg)=event.current_target().and_then(|t|t.dyn_into::<web_sys::Element>().ok()){let _=svg.release_pointer_capture(event.pointer_id());}
                }
                on:pointercancel=move |_|finish(false)>
                <defs><marker id="arrow" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="6" markerHeight="6" orient="auto-start-reverse"><path class="arrow-head" d="M 0 0 L 10 5 L 0 10 z" /></marker></defs>
                <g transform=move ||{let (left,top,width,height)=camera.get();let scale=zoom.get();let offset=pan.get();format!("translate({} {}) scale({scale})",offset.0+(left+width/2.0)*(1.0-scale),offset.1+(top+height/2.0)*(1.0-scale))}>
                    <For each=move ||territories.with(|t|t.keys().cloned().collect::<Vec<_>>()) key=Clone::clone children=move |id| {
                        view!{<path class="territory type-lightning" class:dimmed=move ||focus.with(Option::is_some) d=move ||territories.with(|t|t.get(&id).cloned()) />}
                    } />
                    <For each=move ||{relationships.get().into_iter().filter(|e|matches!(e.kind,crate::relationships::EdgeKind::Declared)).collect::<Vec<_>>()} key=|link|link.id.clone() children=move |link| {
                        let id=link.id.clone();
                        let path=Memo::new(move |_|routes.with(|routes|routes.get(&id).map(|route|route.path.clone())));
                        view!{<path class="connection" class:dimmed=move ||focus.with(|f|f.as_ref().is_some_and(|f|!f.line(&link))) marker-end="url(#arrow)" d=move ||path.get().unwrap_or_default() />}
                    } />
                    <For each=move ||{relationships.get().into_iter().filter(|e|!matches!(e.kind,crate::relationships::EdgeKind::Declared)).collect::<Vec<_>>()} key=|edge|edge.id.clone() children=move |edge| {
                        let id=edge.id;let data=Memo::new(move |_|relationships.with(|edges|edges.iter().find(|e|e.id==id).cloned()));
                        view!{<crate::edges::ObservedEdge data nodes=cards routes focus selected />}
                    } />
                    <For each=move ||cards.get() key=|node|node.id.clone() children=move |node| {
                        let id=node.id;
                        let data=Memo::new(move |_|cards.with(|cards|cards.iter().find(|n|n.id==id).cloned()));
                        view!{<CanvasTile data cell selected layout focus readings watch suppress_click
                            on_move=move |id:&str,delta|{let moving=followers(id);cards.with_untracked(|cards|layout.update(|l|l.drag(id,&moving,delta,cards)));}
                            on_drop=move |id:&str|{let moving=followers(id);cards.with_untracked(|cards|relationships.with_untracked(|edges|layout.update(|l|l.drop_card(id,&moving,cards,edges))));save();} />}
                    } />
                    <crate::effects::Effects watch cards relationships routes layout focus />
                </g>
            </svg>
            <div class="graph-toolbar"><button class="pause" title="Freeze the canvas. The cell keeps running." aria-pressed=move ||watch.paused.get().to_string() on:click=move |_|watch.toggle_pause()>{move ||if watch.paused.get(){"Resume"}else{"Pause"}}</button><button aria-label="Zoom out" on:click=move |_|{interacted.set(true);zoom.update(|z|*z=(*z/1.2).max(crate::canvas_navigation::MIN_ZOOM));}>"−"</button><span>{move ||format!("{:.0}%",zoom.get()*100.0)}</span><button aria-label="Zoom in" on:click=move |_|{interacted.set(true);zoom.update(|z|*z=(*z*1.2).min(crate::canvas_navigation::MAX_ZOOM));}>"+"</button><button on:click=move |_|fit()>"Fit to cell"</button><button title="Arrange every card again, including the ones you moved" on:click=move |_|{layout.set(Layout::default());update();fit();}>"Auto-arrange"</button></div>
            <Show when=move ||save_error.get()><div class="layout-notice" role="status">"Layout could not be saved in this browser."</div></Show>
            <div class="graph-legend"><span>"Pinch to zoom · scroll to pan · drag or arrow keys to arrange"</span></div>
        </div>
    }
}
#[component]
#[allow(clippy::too_many_lines, reason = "one card in each of its four faces")]
fn CanvasTile(
    data: Memo<Option<CanvasNode>>,
    cell: RwSignal<Option<EnvironmentCell>>,
    selected: RwSignal<String>,
    layout: RwSignal<Layout>,
    focus: Memo<Option<Focus>>,
    readings: Memo<BTreeMap<String, Reading>>,
    watch: Watch,
    suppress_click: RwSignal<bool>,
    on_move: impl Fn(&str, (f64, f64)) + Copy + Send + Sync + 'static,
    on_drop: impl Fn(&str) + Copy + Send + Sync + 'static,
) -> impl IntoView {
    let status = move || {
        data.with(|node| {
            let owner = &node.as_ref()?.owner;
            cell.with(|cell| {
                let mut components = cell.as_ref()?.components.items.iter();
                components.find(|c| c.id == *owner).map(health)
            })
        })
        .unwrap_or("unknown")
    };
    let reading = Memo::new(move |_| {
        data.with(|n| {
            let owner = &n.as_ref()?.owner;
            readings.with(|readings| readings.get(owner).cloned())
        })
        .unwrap_or_default()
    });
    let doing = move || {
        data.with(|n| {
            let id = &n.as_ref()?.id;
            watch.actions.with(|actions| {
                actions.get(id).map(|action| match &action.state {
                    crate::live::State::Failed(how) => format!(", last action: {how}"),
                    _ => ", action running".into(),
                })
            })
        })
        .unwrap_or_default()
    };
    let face = Memo::new(move |_| data.with(|n| n.as_ref().map_or(Face::Full, CanvasNode::face)));
    let position = Memo::new(move |_| {
        data.with(|n| {
            n.as_ref()
                .map(|n| layout.with(|layout| canvas_model::world_position(n, &layout.positions)))
        })
        .unwrap_or_default()
    });
    let width = move || data.with(|n| n.as_ref().map_or(0.0, CanvasNode::width));
    let height = move || data.with(|n| n.as_ref().map_or(0.0, CanvasNode::height));
    let embedded = move || data.with(|n| n.as_ref().is_some_and(CanvasNode::is_embedded));
    let class = move || {
        data.with(|n| {
            n.as_ref().map(|n| {
                format!(
                    "graph-node type-{} face-{}{}{}{}{}",
                    canvas_model::appearance(n.kind).0,
                    match n.face() {
                        Face::Full => "full",
                        Face::Main => "main",
                        Face::Chip => "chip",
                        Face::Dot => "dot",
                    },
                    if selected.get() == n.id {
                        " active"
                    } else {
                        ""
                    },
                    if n.is_embedded() {
                        " embedded-node"
                    } else {
                        ""
                    },
                    if focus.with(|f| f.as_ref().is_some_and(|f| !f.card(&n.id))) {
                        " dimmed"
                    } else {
                        ""
                    },
                    if reading.with(|r| r.stale) {
                        " stale-reading"
                    } else {
                        ""
                    },
                )
            })
        })
    };
    // Smaller cards leave things out. Hovering still says what this is.
    let hint = move || {
        data.with(|n| {
            n.as_ref()
                .filter(|n| n.face() != Face::Full)
                .map(|n| format!("{} · {}", n.name, n.build))
        })
    };
    let icon = move || match face.get() {
        Face::Full => "translate(16 12) scale(.65)",
        Face::Main => "translate(11 9) scale(.7)",
        Face::Chip => "translate(8 7) scale(.58)",
        Face::Dot => "translate(6.6 6.6) scale(.7)",
    };
    // Left edge, baseline and room for the name.
    let name = move || {
        let (x, y, letter) = match face.get() {
            Face::Full => return (17.0, 52.0, 26),
            Face::Main => (32.0, 23.0, 9.0),
            Face::Chip => (27.0, 19.0, 8.2),
            Face::Dot => return (15.0, -7.0, 26),
        };
        let (mut room, mut used) = (0, letter);
        while used <= width() - x - 18.0 {
            room += 1;
            used += letter;
        }
        (x, y, room)
    };
    let key = move |event: &web_sys::KeyboardEvent| {
        let step = if event.shift_key() { 40.0 } else { 10.0 };
        match event.key().as_str() {
            "ArrowLeft" => Some((-step, 0.0)),
            "ArrowRight" => Some((step, 0.0)),
            "ArrowUp" => Some((0.0, -step)),
            "ArrowDown" => Some((0.0, step)),
            _ => None,
        }
    };
    view! {
        <g data-node-id=move ||data.get().map(|n|n.id) class=class
            transform=move ||{let p=position.get();format!("translate({} {})",p.0,p.1)}
            role="button" tabindex="0" aria-label=move ||data.get().map(|n|format!("Inspect {}{}{}",n.name,n.parent.map(|p|format!(" in {p}")).unwrap_or_default(),doing()))
            on:click=move |_|{if !suppress_click.get_untracked()&&let Some(n)=data.get_untracked(){selected.set(n.id);}}
            on:keydown=move |event| {
                let Some(node)=data.get_untracked() else{return;};
                if matches!(event.key().as_str(),"Enter"|" "){event.prevent_default();selected.set(node.id);return;}
                let Some(delta)=key(&event) else{return;};
                event.prevent_default();selected.set(node.id.clone());on_move(&node.id,delta);
            }
            on:keyup=move |event|{if key(&event).is_some() && let Some(node)=data.get_untracked(){on_drop(&node.id);}}>
            {move ||data.get().filter(|n|n.children_height>0.0).map(|n|{let o=n.outset();let (w,h)=n.footprint();view!{<rect class="component-group" x={-o} y={-o} width=w height=h rx="0" />}})}
            {move ||hint().map(|hint|view!{<title>{hint}</title>})}
            <rect class="node-body" width=width height=height rx="0" />
            <path class="type-icon" transform=icon d=move ||data.get().map(|n|canvas_model::appearance(n.kind).2) />
            <text class="node-name" x=move ||name().0 y=move ||name().1>{move ||data.get().map(|n|short(&n.name,name().2))}</text>
            <Show when=move ||face.get()==Face::Full>
                <text class="node-kind" x="39" y="25">{move ||data.get().map(|n|canvas_model::appearance(n.kind).1)}</text>
                <Show when=move ||data.get().is_some_and(|n|n.candidate)>
                    <g class="candidate-tag"><title>"A candidate build: built from source, not a catalog release"</title><rect x="176" y="12" width="68" height="17" rx="0" /><text x="210" y="24" text-anchor="middle">"CANDIDATE"</text></g>
                </Show>
                <text class="node-impl" x="17" y="73">{move ||data.get().map(|n|if n.is_embedded(){"Embedded · shares parent process".into()}else{short(&n.build,30)})}</text>
                <Show when=move ||!embedded()><text class="node-health" x="17" y="132">{status}</text></Show>
            </Show>
            <Show when=move ||face.get()==Face::Main>
                <text class="node-impl" x="11" y=move ||height()-11.0>{move ||data.get().map(|n|short(&n.build,name().2+8))}</text>
            </Show>
            <Show when=move ||embedded()&&face.get()==Face::Chip><text class="node-impl" x="27" y="34">"Embedded"</text></Show>
            <Show when=move ||!embedded()>
                <Show when=move ||face.get()!=Face::Dot><NodeBalance reading data /></Show>
                <circle class=move ||format!("status-dot {}",status()) cx=move ||match face.get(){Face::Full=>241.0,Face::Dot=>width()-1.0,_=>width()-12.0}
                    cy=move ||match face.get(){Face::Full=>127.0,Face::Main=>17.0,Face::Chip=>14.0,Face::Dot=>1.0} r=move ||if face.get()==Face::Full{4.0}else{3.5} />
            </Show>
        </g>
    }
}
pub fn short(value: &str, max: usize) -> String {
    if value.chars().count() > max {
        format!("{}…", value.chars().take(max - 1).collect::<String>())
    } else {
        value.into()
    }
}
