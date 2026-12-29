use crate::{
    activity::{self, ActivityList, Replay, Timeline, ViewPicker},
    board::{Board, BoardPanel},
    graph::Graph,
    inspector::{ComponentDiagnostics, ComponentPanel, time},
    model::{cell_name, cell_phase},
    system::BlockHeight,
    watch::{Scene, Watch},
};
use leptos::prelude::*;
use proofstorm_view::{EnvironmentCell, SystemView};
use std::collections::BTreeSet;

#[component]
#[allow(
    clippy::too_many_lines,
    reason = "one view of the canvas, the inspector and the history drawer"
)]
pub fn CellPanel(
    cell: RwSignal<Option<EnvironmentCell>>,
    selected_component: RwSignal<String>,
    history_pages: RwSignal<usize>,
    zoom: RwSignal<f64>,
    pan: RwSignal<(f64, f64)>,
    telemetry: RwSignal<Option<SystemView>>,
    drawer: RwSignal<&'static str>,
    /// Changes whenever the journal does.
    journal: RwSignal<u64>,
    /// Changes whenever something was measured.
    measured: RwSignal<u64>,
    replaying: RwSignal<bool>,
) -> impl IntoView {
    provide_context(crate::inspector::InspectorExpansion {
        selected: selected_component,
        cell,
        open: RwSignal::new(BTreeSet::new()),
    });
    let board = Board::new(cell, drawer, journal);
    let watch = Watch::new(cell, journal, measured, replaying);
    let scene = Scene::new(watch, cell, telemetry, selected_component);
    let expanded = RwSignal::new(drawer.get_untracked() == "board");
    let list = RwSignal::new(activity::list_first());
    // The activity row an "Open in activity" asked for.
    let focus = RwSignal::new(None::<u64>);
    Effect::new(move |_| {
        if focus.get().is_some() {
            list.set(true);
        }
    });
    Effect::new(move |_| {
        if let (Some(sequence), "activity", true) = (focus.get(), drawer.get(), list.get()) {
            request_animation_frame(move || {
                if let Some(row) = web_sys::window()
                    .and_then(|window| window.document())
                    .and_then(|document| {
                        document.get_element_by_id(&format!("activity-{sequence}"))
                    })
                {
                    row.scroll_into_view();
                }
            });
        }
    });
    let open_post = move |number: u64| {
        board.selected.set(Some(number));
        expanded.set(true);
        drawer.set("board");
    };
    view! {
        <Show when=move || cell.get().is_some()>
            <section class="cell-workspace">
                <div class="canvas-heading">
                    {move || cell.get().map(|cell| view! {<h1 title=cell.id.clone()>{cell_name(&cell)}</h1><span class="phase-badge">{cell_phase(&cell)}</span><span class="cell-count">{format!("{} components · {} embedded",cell.components.items.len(),cell.components.items.iter().filter_map(|c|c.details.as_ref()).map(|d|d.embedded.len()).sum::<usize>())}</span>})}
                    <Show when=move || replaying.get()><button class="replay-badge" title="Back to the present" on:click=move |_| watch.go_live()>{move || format!("Replaying {}", time(watch.time.get() / 1000))}</button></Show>
                    <BlockHeight telemetry=scene.telemetry cell />
                </div>
                {move || cell.get().and_then(|cell| cell.read_error).map(|_|view!{<div class="notice warning">"This cell’s history uses an incompatible format."</div>})}
                {move || cell.get().filter(|cell| cell_phase(cell) == "blocked").and_then(|cell| cell.runtime.message).map(|message|view!{<div class="notice warning">{message}</div>})}
                <div class="canvas-layout">
                    <Graph scene watch selected=selected_component zoom pan />
                    <Show when=move || !selected_component.get().is_empty()>
                        <aside class="inspector" aria-label="Component details">
                            <div class="inspector-heading"><span>"Component"</span><button class="icon-button" aria-label="Close component details" on:click=move |_| selected_component.set(String::new())>"×"</button></div>
                            {move || cell.get().and_then(|cell| crate::canvas_model::selected_owner(&cell, &selected_component.get()).cloned().map(|component| (cell,component))).map(|(cell,component)| view!{<ComponentPanel component cell telemetry=scene.telemetry selection=selected_component.get() />})}
                            <crate::relationship_panel::RelationshipPanel telemetry=scene.telemetry cell selected=selected_component />
                            // Keep interactive diagnostics mounted across environment snapshots.
                            // A different component or cell incarnation gets a fresh control state.
                            <For
                                each=move || cell.get().and_then(|cell|cell.components.items.iter().find(|c|c.id==selected_component.get()).cloned().map(|c|(cell,c)))
                                key=|(cell,component)| (cell.id.clone(),cell.layout_id.clone(),component.id.clone())
                                children=move |(initial_cell,initial_component)| {
                                    let id = initial_component.id.clone();
                                    let live_component = Signal::derive(move || cell.get().and_then(|cell|cell.components.items.into_iter().find(|c|c.id==id)).unwrap_or_else(||initial_component.clone()));
                                    let live_cell = Signal::derive(move || cell.get().unwrap_or_else(||initial_cell.clone()));
                                    view!{<ComponentDiagnostics component=live_component cell=live_cell />}
                                }
                            />
                        </aside>
                    </Show>
                </div>
                <section class=move || match (drawer.get().is_empty(), expanded.get()) { (true, _) => "history-drawer", (false, false) => "history-drawer open", (false, true) => "history-drawer open expanded" } aria-label="Cell history">
                    <div class="drawer-tabs" role="tablist" aria-label="History">
                        <button role="tab" aria-selected=move || drawer.get() == "agents" aria-expanded=move || drawer.get() == "agents" on:click=move |_| drawer.update(|tab| *tab=if *tab == "agents" { "" } else { "agents" })>"Agents "<span>{move || cell.get().map(|cell| format!("{}{}", cell.agents.items.len(), if cell.agents.next_cursor.is_some() { "+" } else { "" }))}</span></button>
                        <button role="tab" aria-selected=move || drawer.get() == "activity" aria-expanded=move || drawer.get() == "activity" on:click=move |_| drawer.update(|tab| *tab=if *tab == "activity" { "" } else { "activity" })>"Activity "<span>{move || cell.get().map(|cell| format!("{}{}", cell.activity.items.len(), if cell.activity.next_cursor.is_some() { "+" } else { "" }))}</span></button>
                        <button role="tab" aria-selected=move || drawer.get() == "board" aria-expanded=move || drawer.get() == "board" on:click=move |_| { if drawer.get_untracked() == "board" { drawer.set(""); } else { expanded.set(true); drawer.set("board"); } }>"Board "<span>{move || board.view.with(|view| view.as_ref().map(|view| view.total))}</span></button>
                        <Show when=move || cell.get().and_then(|l| l.resources).is_some_and(|r| !r.retained_storage.is_empty())><button role="tab" aria-selected=move || drawer.get() == "storage" on:click=move |_| drawer.update(|tab| *tab=if *tab=="storage" {""} else {"storage"})>"Retained storage"</button></Show>
                        <span class="drawer-spacer"></span>
                        <Show when=move || drawer.get() == "activity"><Replay watch /><ViewPicker list /></Show>
                        <Show when=move || !drawer.get().is_empty()><button class="icon-button drawer-size" aria-label=move || if expanded.get() { "Shrink history" } else { "Expand history" } aria-pressed=move || expanded.get().to_string() on:click=move |_| expanded.update(|expanded| *expanded = !*expanded)>{move || if expanded.get() { "↧" } else { "↥" }}</button><button class="icon-button" aria-label="Close history" on:click=move |_| drawer.set("")>"⌄"</button></Show>
                    </div>
                    <Show when=move || !drawer.get().is_empty()><div class=move || if drawer.get() == "board" { "drawer-content board-content" } else { "drawer-content" } role="tabpanel">
                        <Show when=move || drawer.get() == "board"><BoardPanel board drawer focus /></Show>
                        <Show when=move || drawer.get() == "activity" && !list.get()><Timeline watch scene selected=selected_component open_post /></Show>
                        <Show when=move || drawer.get() == "activity" && list.get()><ActivityList cell focus open_post /></Show>
                        <Show when=move || drawer.get() == "agents">{move || cell.get().map(|cell| view! {
                            <div class="agent-list">{cell.agents.items.iter().map(|agent| {
                                let initial = agent.principal_id.chars().next().map_or_else(|| "?".to_owned(), |c| c.to_uppercase().to_string());
                                let actions = if agent.action_count == 1 { "1 action".to_owned() } else { format!("{} actions", agent.action_count) };
                                view!{<div class="agent-row"><span class="avatar">{initial}</span><div><strong>{agent.principal_id.clone()}</strong><small>{format!("{actions} · last {}", time(agent.last_action_at_unix))}</small></div></div>}
                            }).collect_view()}{cell.agents.items.is_empty().then(||view!{<p class="quiet-empty">"No agents have acted in this cell yet"</p>})}</div>
                        })}</Show>
                        <Show when=move || drawer.get() == "storage"><div class="retained-storage">{move || cell.get().and_then(|l|l.resources).map(|r|r.retained_storage.into_iter().map(|(name,size)|view!{<div class="balance-row"><span>{name}</span><strong>{size}</strong></div>}).collect_view())}</div></Show>
                        <Show when=move || (drawer.get() == "agents" || drawer.get() == "activity" && list.get()) && cell.get().is_some_and(|cell| if drawer.get() == "activity" { cell.activity.next_cursor.is_some() } else { cell.agents.next_cursor.is_some() })><button class="load-more" on:click=move |_| history_pages.update(|pages| *pages += 1)>"Load more"</button></Show>
                    </div></Show>
                </section>
            </section>
        </Show>
    }
}
