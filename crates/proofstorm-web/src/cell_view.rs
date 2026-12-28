use crate::{
    board::{Board, BoardPanel},
    graph::Graph,
    inspector::{ComponentDiagnostics, ComponentPanel, time},
    model::{cell_name, cell_phase, label},
    system::BlockHeight,
};
use leptos::prelude::*;
use proofstorm_core::{OperationKind, OperationPhase};
use proofstorm_view::{EnvironmentCell, SystemView};
use std::collections::BTreeSet;

#[component]
pub fn CellPanel(
    cell: RwSignal<Option<EnvironmentCell>>,
    selected_component: RwSignal<String>,
    history_pages: RwSignal<usize>,
    zoom: RwSignal<f64>,
    pan: RwSignal<(f64, f64)>,
    telemetry: RwSignal<Option<SystemView>>,
    drawer: RwSignal<&'static str>,
) -> impl IntoView {
    provide_context(crate::inspector::InspectorExpansion {
        selected: selected_component,
        cell,
        open: RwSignal::new(BTreeSet::new()),
    });
    let board = Board::new(cell, drawer);
    let expanded = RwSignal::new(false);
    // The activity row an "Open in activity" asked for.
    let focus = RwSignal::new(None::<u64>);
    Effect::new(move |_| {
        if let (Some(sequence), "activity") = (focus.get(), drawer.get()) {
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
                    <BlockHeight telemetry cell />
                </div>
                {move || cell.get().and_then(|cell| cell.read_error).map(|_|view!{<div class="notice warning">"This cell’s history uses an incompatible format."</div>})}
                {move || cell.get().filter(|cell| cell_phase(cell) == "blocked").and_then(|cell| cell.runtime.message).map(|message|view!{<div class="notice warning">{message}</div>})}
                <div class="canvas-layout">
                    <Graph cell selected=selected_component zoom pan telemetry />
                    <Show when=move || !selected_component.get().is_empty()>
                        <aside class="inspector" aria-label="Component details">
                            <div class="inspector-heading"><span>"Component"</span><button class="icon-button" aria-label="Close component details" on:click=move |_| selected_component.set(String::new())>"×"</button></div>
                            {move || cell.get().and_then(|cell| crate::canvas_model::selected_owner(&cell, &selected_component.get()).cloned().map(|component| (cell,component))).map(|(cell,component)| view!{<ComponentPanel component cell telemetry selection=selected_component.get() />})}
                            <crate::relationship_panel::RelationshipPanel telemetry cell selected=selected_component />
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
                        <Show when=move || !drawer.get().is_empty()><button class="icon-button drawer-size" aria-label=move || if expanded.get() { "Shrink history" } else { "Expand history" } aria-pressed=move || expanded.get().to_string() on:click=move |_| expanded.update(|expanded| *expanded = !*expanded)>{move || if expanded.get() { "↧" } else { "↥" }}</button><button class="icon-button" aria-label="Close history" on:click=move |_| drawer.set("")>"⌄"</button></Show>
                    </div>
                    <Show when=move || !drawer.get().is_empty()><div class=move || if drawer.get() == "board" { "drawer-content board-content" } else { "drawer-content" } role="tabpanel">
                        <Show when=move || drawer.get() == "board"><BoardPanel board drawer focus /></Show>
                        <Show when=move || drawer.get() == "activity">{move || cell.get().map(|cell| view! {
                            <div class="activity-list">{cell.activity.items.iter().map(|activity| {
                                let phase = label(&activity.phase);
                                let sequence = activity.sequence;
                                let post = (activity.kind == OperationKind::BoardPost).then(|| view! {<button class="activity-post" on:click=move |_| open_post(sequence)>{format!("Open post #{sequence}")}</button>});
                                // A command that exited non-zero failed, whatever the action's phase.
                                let failed = activity.native_exit_code.is_some_and(|code| code != 0);
                                let title = match activity.command.clone() {
                                    // A program with no safe subcommand to show reads as itself.
                                    Some(command) if command.summary.is_empty() => view! {<strong class="activity-command">{command.program}</strong>}.into_any(),
                                    Some(command) => view! {<strong class="activity-command">{command.program.map(|program| view! {<span class="activity-program">{program}" "</span>})}{command.summary}</strong>}.into_any(),
                                    None => view! {<strong>{proofstorm_view::action_title(activity.kind)}</strong>}.into_any(),
                                };
                                let private = activity.command.as_ref().is_some_and(|command| command.private_output);
                                // A completed command says only how it exited.
                                let (outcome, when) = match (activity.phase, activity.native_exit_code) {
                                    (OperationPhase::Succeeded, Some(code)) => (format!("Exit {code}"), time(activity.accepted_at_unix)),
                                    (phase, code) => (proofstorm_view::outcome_title(phase).to_owned(), code.map_or_else(|| time(activity.accepted_at_unix), |code| format!("Exit {code}"))),
                                };
                                view! {<div id=format!("activity-{sequence}") class=move || if focus.get() == Some(sequence) { "activity-row focused" } else { "activity-row" }><span class=if failed { "activity-dot failed".to_owned() } else { format!("activity-dot {phase}") }></span><div class="activity-main">{title}<small>{if activity.components.is_empty() { activity.principal_id.clone() } else { format!("{} · {}",activity.components.join(", "),activity.principal_id) }}</small>{post}<details class="action-details"><summary>"Details"</summary><code>{format!("{} · {}{}",label(&activity.kind),activity.id,if private { " · output kept private" } else { "" })}</code></details></div><div class=if failed { "activity-outcome failed" } else { "activity-outcome" }><span>{outcome}</span><small>{when}</small></div></div>}
                            }).collect_view()}{cell.activity.items.is_empty().then(|| view!{<p class="quiet-empty">"No activity"</p>})}</div>
                        })}</Show>
                        <Show when=move || drawer.get() == "agents">{move || cell.get().map(|cell| view! {
                            <div class="agent-list">{cell.agents.items.iter().map(|agent| {
                                let initial = agent.principal_id.chars().next().map_or_else(|| "?".to_owned(), |c| c.to_uppercase().to_string());
                                let actions = if agent.action_count == 1 { "1 action".to_owned() } else { format!("{} actions", agent.action_count) };
                                view!{<div class="agent-row"><span class="avatar">{initial}</span><div><strong>{agent.principal_id.clone()}</strong><small>{format!("{actions} · last {}", time(agent.last_action_at_unix))}</small></div></div>}
                            }).collect_view()}{cell.agents.items.is_empty().then(||view!{<p class="quiet-empty">"No agents have acted in this cell yet"</p>})}</div>
                        })}</Show>
                        <Show when=move || drawer.get() == "storage"><div class="retained-storage">{move || cell.get().and_then(|l|l.resources).map(|r|r.retained_storage.into_iter().map(|(name,size)|view!{<div class="balance-row"><span>{name}</span><strong>{size}</strong></div>}).collect_view())}</div></Show>
                        <Show when=move || matches!(drawer.get(), "activity" | "agents") && cell.get().is_some_and(|cell| if drawer.get() == "activity" { cell.activity.next_cursor.is_some() } else { cell.agents.next_cursor.is_some() })><button class="load-more" on:click=move |_| history_pages.update(|pages| *pages += 1)>"Load more"</button></Show>
                    </div></Show>
                </section>
            </section>
        </Show>
    }
}
