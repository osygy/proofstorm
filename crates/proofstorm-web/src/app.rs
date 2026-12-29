use crate::{
    cell_view::CellPanel,
    client,
    model::{cell_name, cell_phase},
    system::{SystemPanel, SystemSummary},
    theme::ThemePicker,
};
use leptos::prelude::*;
use proofstorm_view::{EnvironmentCell, EnvironmentView, ObserverStatus};
use wasm_bindgen::{JsCast, closure::Closure};

const LOGO_SVG: &str = include_str!("../assets/proofstorm-logo.svg");
/// The least time between two whole reloads caused by journal changes.
const RELOAD_MS: f64 = 5000.0;
const WORDMARK_SVG: &str = include_str!("../assets/proofstorm-word-mark.svg");

#[component]
#[allow(
    clippy::too_many_lines,
    reason = "top-level view owns its subscription and refresh lifecycle"
)]
pub fn App() -> impl IntoView {
    crate::freshness::provide_clock();
    crate::gui::provide_launcher();
    crate::connections::provide_connections();
    let route = crate::navigation::Navigation::new();
    let system_open = route.system;
    let catalog_open = route.catalog;
    let catalog_builds = route.builds;
    Effect::new(move |_| {
        if system_open.get() {
            catalog_open.set(false);
        }
    });
    let navigation = RwSignal::new(crate::browser::is_wide().unwrap_or(true));
    let drawer = RwSignal::new(crate::activity::first_tab());
    crate::activity::remember_tab(drawer);
    let replaying = RwSignal::new(false);
    let telemetry = RwSignal::new(None::<proofstorm_view::SystemView>);
    let telemetry_error = RwSignal::new(false);
    let telemetry_refresh = RwSignal::new(0_u64);
    let zoom = RwSignal::new(1.0_f64);
    let pan = RwSignal::new((0.0_f64, 0.0_f64));
    let environment = RwSignal::new(None::<EnvironmentView>);
    let selected = route.cell;
    let detail = RwSignal::new(None::<EnvironmentCell>);
    let component = route.component;
    let error = RwSignal::new(None::<String>);
    let connected = RwSignal::new(false);
    crate::freshness::provide_connection(connected, telemetry_error);
    let loaded = RwSignal::new(false);
    let observer = RwSignal::new(None::<ObserverStatus>);
    let history_pages = RwSignal::new(1_usize);
    let refresh = RwSignal::new(0_u64);
    let search = RwSignal::new(String::new());
    let refresher = move || refresh.update(|n| *n = n.wrapping_add(1));
    let journal = RwSignal::new(0_u64);
    // Agents can change the journal many times a second, and reading a whole
    // cell takes many requests. The first change reloads, then one in 5 s does.
    let reloaded_at = StoredValue::new(f64::NEG_INFINITY);
    let reload_waiting = StoredValue::new(false);
    let reload_soon = move || {
        if reload_waiting.get_value() {
            return;
        }
        reload_waiting.set_value(true);
        let wait = (reloaded_at.get_value() + RELOAD_MS - js_sys::Date::now()).max(0.0);
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "between zero and RELOAD_MS"
        )]
        gloo_timers::callback::Timeout::new(wait as u32, move || {
            reload_waiting.set_value(false);
            refresher();
        })
        .forget();
    };

    let previous_cell = StoredValue::new(String::new());
    Effect::new(move |_| {
        let id = selected.get();
        if previous_cell.get_value() != id {
            previous_cell.set_value(id);
            detail.set(None);
            zoom.set(1.0);
            pan.set((0.0, 0.0));
            history_pages.set(1);
        }
    });

    // Selection changes also request a snapshot.
    crate::browser::reread(
        move || {
            refresh.track();
            selected.track();
            history_pages.track();
            true
        },
        move || async move {
            reloaded_at.set_value(js_sys::Date::now());
            let result = client::environment().await;
            match result {
                Ok(view) => {
                    let mut id = selected.get_untracked();
                    // Compare successful inventories so normal refreshes and reconnects
                    // preserve selection, while a newly observed cell opens its canvas.
                    let new_cell = environment.with_untracked(|previous| {
                        previous.as_ref().and_then(|previous| {
                            view.cells
                                .items
                                .iter()
                                .find(|cell| {
                                    !previous.cells.items.iter().any(|old| old.id == cell.id)
                                })
                                .map(|cell| cell.id.clone())
                        })
                    });
                    if let Some(new_cell) = new_cell {
                        id = new_cell;
                        system_open.set(false);
                        catalog_open.set(false);
                        search.set(String::new());
                    } else if !view.cells.items.iter().any(|cell| cell.id == id) {
                        id = view
                            .cells
                            .items
                            .first()
                            .map(|cell| cell.id.clone())
                            .unwrap_or_default();
                    }
                    if selected.get_untracked() != id {
                        route.replace_next();
                        selected.set(id.clone());
                        detail.set(None);
                        component.set(String::new());
                        zoom.set(1.0);
                        pan.set((0.0, 0.0));
                        history_pages.set(1);
                    }
                    environment.set(Some(view));
                    if id.is_empty() {
                        detail.set(None);
                        error.set(None);
                    } else {
                        match client::cell(&id, history_pages.get_untracked()).await {
                            Ok(cell) if selected.get_untracked() == id => {
                                if crate::canvas_model::selected_owner(
                                    &cell,
                                    &component.get_untracked(),
                                )
                                .is_none()
                                    && !component.get_untracked().is_empty()
                                {
                                    route.replace_next();
                                    component.set(String::new());
                                }
                                detail.set(Some(cell));
                                error.set(None);
                            }
                            Err(message) if selected.get_untracked() == id => {
                                error.set(Some(message));
                            }
                            _ => {}
                        }
                    }
                    match client::observer().await {
                        Ok(status) => observer.set(Some(status)),
                        Err(_) => observer.set(None),
                    }
                }
                Err(message) => error.set(Some(message)),
            }
            loaded.set(true);
        },
    );
    crate::browser::reread(
        move || {
            telemetry_refresh.track();
            true
        },
        move || async move {
            match client::system().await {
                Ok(view) => {
                    telemetry.set(Some(view));
                    telemetry_error.set(false);
                }
                Err(_) => telemetry_error.set(true),
            }
        },
    );
    // Native EventSource reconnects automatically. Every connection gets an invalidation.
    match web_sys::EventSource::new("/v1/events") {
        Ok(source) => {
            let on_event = Closure::<dyn FnMut(web_sys::MessageEvent)>::new(move |_| {
                // The first event of a connection stands for all that was missed.
                if !connected.get_untracked() {
                    connected.set(true);
                    journal.update(|n| *n = n.wrapping_add(1));
                    telemetry_refresh.update(|n| *n = n.wrapping_add(1));
                }
                refresher();
            });
            let on_activity = Closure::<dyn FnMut(web_sys::MessageEvent)>::new(move |_| {
                connected.set(true);
                journal.update(|n| *n = n.wrapping_add(1));
                reload_soon();
            });
            let _ = source
                .add_event_listener_with_callback("activity", on_activity.as_ref().unchecked_ref());
            let on_telemetry = Closure::<dyn FnMut(web_sys::MessageEvent)>::new(move |_| {
                connected.set(true);
                telemetry_refresh.update(|n| *n = n.wrapping_add(1));
            });
            let _ = source.add_event_listener_with_callback(
                "telemetry",
                on_telemetry.as_ref().unchecked_ref(),
            );
            let on_error = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| connected.set(false));
            let _ = source
                .add_event_listener_with_callback("environment", on_event.as_ref().unchecked_ref());
            source.set_onerror(Some(on_error.as_ref().unchecked_ref()));
            let connection =
                StoredValue::new_local((source, on_event, on_activity, on_telemetry, on_error));
            on_cleanup(move || connection.with_value(|(source, ..)| source.close()));
        }
        Err(_) => error.set(Some(
            "This browser could not open the live event stream.".into(),
        )),
    }
    // Retry failed snapshots even when an otherwise healthy stream is quiet.
    let retry = gloo_timers::callback::Interval::new(5000, move || {
        if telemetry_error.get_untracked() {
            telemetry_refresh.update(|n| *n = n.wrapping_add(1));
        }
        if error.get_untracked().is_some() {
            refresher();
        }
    });
    let _retry = StoredValue::new_local(retry);
    view! {
        <header class="app-header">
            <button class="icon-button" aria-label="Toggle cell navigation" aria-expanded=move || navigation.get() on:click=move |_| navigation.update(|open| *open = !*open)><svg class="ui-icon" viewBox="0 0 24 24" aria-hidden="true"><path d="M4 6h16M4 12h16M4 18h16" /></svg></button>
            <a class="brand" href="/" aria-label="Proofstorm home"><span class="brand-mark" aria-hidden="true" inner_html=LOGO_SVG></span><span class="brand-wordmark" aria-hidden="true" inner_html=WORDMARK_SVG></span></a>
            {move || environment.with(|v| v.as_ref().map(|v| v.workspace_id.clone())).filter(|id| id != proofstorm_view::DEFAULT_WORKSPACE).map(|id| view! {<span class="header-context">{id}</span>})}
            <div class="header-right"><crate::gui::ViewOnly /><Show when=move || replaying.get() fallback=move || view! {<crate::freshness::FreshnessStatus unix=Signal::derive(move ||telemetry.get().map_or(0,|s|s.sampled_at_unix)) failed=Signal::derive(move ||error.get().is_some()||telemetry.get().is_some_and(|s|s.error.is_some()||s.cells.iter().any(|l|l.error.is_some()||l.metrics_error.is_some()))) />}><span class="freshness-status freshness-delayed" role="status"><i aria-hidden="true"></i>"Replaying"</span></Show><crate::gui::GuiControls /></div>
        </header>
        <div class=move || if navigation.get() { "workspace-shell" } else { "workspace-shell nav-collapsed" }>
            <aside class="sidebar" aria-label="Workspace navigation">
                <SystemSummary telemetry open=system_open />
                <div class="section-label"><span>"Storm cells"</span><span>{move || environment.get().map_or(0, |v| v.cells.items.len())}</span></div>
                <div class="cell-search"><svg class="ui-icon" viewBox="0 0 24 24" aria-hidden="true"><circle cx="10.5" cy="10.5" r="6.5" /><path d="m16 16 4 4" /></svg><input class="search" aria-label="Find a storm cell" placeholder="Find a storm cell…" prop:value=move || search.get() on:input=move |ev| search.set(event_target_value(&ev)) /></div>
                <nav class="cell-list" aria-label="Storm cells">{move || {
                    let query = search.get().to_lowercase();
                    environment.get().map(|v| v.cells.items.into_iter().filter(|cell| cell_name(cell).to_lowercase().contains(&query)).map(|cell| {
                        let id = cell.id.clone(); let active_id = id.clone();
                        let name = cell_name(&cell); let name_title = name.clone(); let status = cell_phase(&cell);
                        view! { <button class=move || if !catalog_open.get() && !system_open.get() && selected.get() == active_id { "cell-item selected" } else { "cell-item" } on:click=move |_| {
                            system_open.set(false);
                            catalog_open.set(false);
                            if selected.get_untracked() != id { selected.set(id.clone()); detail.set(None); zoom.set(1.0); pan.set((0.0,0.0)); component.set(String::new()); history_pages.set(1); }
                        }><span class="cell-icon" aria-hidden="true"><svg class="ui-icon" viewBox="0 0 24 24"><path d="M7 16H6a4 4 0 1 1 .8-7.92A6 6 0 0 1 18 7a4.5 4.5 0 0 1 .5 8.97H17M13 12l-3 5h4l-3 5" /></svg></span><span class="cell-item-text"><strong title=name_title>{name}</strong><small>{status}</small></span></button> }
                    }).collect_view())
                }}</nav>
                <footer class="sidebar-footer">
                    <button class=move || if catalog_open.get() { "sidebar-footer-link selected" } else { "sidebar-footer-link" } aria-pressed=move || catalog_open.get() on:click=move |_| {
                        system_open.set(false);
                        catalog_open.set(true);
                        if crate::browser::is_wide() == Some(false) {
                            navigation.set(false);
                        }
                    }><svg class="ui-icon" viewBox="0 0 24 24" aria-hidden="true"><path d="M3 3h7v7H3zM14 3h7v7h-7zM3 14h7v7H3zM14 14h7v7h-7z" /></svg><span>"Component catalog"</span><svg class="ui-icon footer-link-chevron" viewBox="0 0 24 24" aria-hidden="true"><path d="m9 5 7 7-7 7" /></svg></button>
                    <div class="sidebar-footer-theme"><span class="sidebar-footer-label">"Theme"</span><ThemePicker /></div>
                </footer>
            </aside>
            <main class=move || if !connected.get() || telemetry_error.get() { "measurements-stale" } else { "" }>
                <div class="notifications">
                    <Show when=move || !connected.get() && loaded.get()><div class="notice warning" role="status">"Connection lost. Values may be stale. Reconnecting…"</div></Show>
                    {move || error.get().map(|message| view! { <div class="notice warning" role="status">{message}<button on:click=move |_| refresher()>"Retry"</button></div> })}
                    {move || observer.get().and_then(|o| o.error).map(|message| view! { <div class="notice warning">{message}</div> })}
                    <Show when=move || telemetry_error.get()><div class="notice warning">"Measurements could not refresh. Showing last observed values."</div></Show>
                </div>
                <Show when=move || system_open.get()><SystemPanel telemetry selected_cell=selected selected_component=component open=system_open /></Show>
                <Show when=move || catalog_open.get()><crate::catalog::CatalogHome builds=catalog_builds /></Show>
                <Show when=move || !system_open.get() && !catalog_open.get()>
                    <CellPanel cell=detail selected_component=component history_pages zoom pan telemetry drawer journal measured=telemetry_refresh replaying />
                    <Show when=move || detail.get().is_none()><div class="empty-state"><span class="empty-mark" aria-hidden="true" inner_html=LOGO_SVG></span><Show when=move || !loaded.get() || !selected.get().is_empty()><h1>"Loading cell…"</h1></Show><Show when=move || loaded.get() && selected.get().is_empty()><crate::gui::EmptyAgentLauncher /></Show></div></Show>
                </Show>
            </main>
        </div>
    }
}
