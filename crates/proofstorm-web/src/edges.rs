use crate::{
    canvas_model::CanvasNode,
    relationships::{Edge, EdgeKind},
    routing::Geometry,
};
use leptos::prelude::*;
use std::collections::BTreeMap;
#[component]
pub fn ObservedEdge(
    data: Memo<Option<Edge>>,
    nodes: RwSignal<Vec<CanvasNode>>,
    routes: Memo<BTreeMap<String, Geometry>>,
    focus: Memo<Option<crate::layout::Focus>>,
    selected: RwSignal<String>,
) -> impl IntoView {
    let path = Memo::new(move |_| {
        data.with(|edge| {
            let id = &edge.as_ref()?.id;
            routes.with(|routes| routes.get(id).map(|route| route.path.clone()))
        })
        .unwrap_or_default()
    });
    let dim = move || {
        focus
            .get()
            .zip(data.get())
            .is_some_and(|(focus, edge)| !focus.line(&edge))
    };
    let amounts = Memo::new(move |_| data.get().map(|e| e.kind));
    let pulse = crate::motion::pulse(amounts);
    let channel = Memo::new(move |_| match amounts.get() {
        Some(EdgeKind::Channel {
            capacity,
            local,
            remote,
            ..
        }) => (capacity, local, remote),
        _ => (1, 0, 0),
    });
    let inspect = move || {
        if let Some(edge) = data.get_untracked() {
            selected.set(edge.from);
        }
    };
    view! {
        <g class=move ||format!("observed-edge {} {} {} {}",if dim(){"dimmed"}else{""},if data.get().is_some_and(|e|e.stale){"stale-edge"}else{""},if data.get().is_some_and(|e|matches!(e.kind,EdgeKind::Channel{active:false,..})){"inactive-edge"}else{""},pulse.get())>
            <Show when=move ||matches!(amounts.get(),Some(EdgeKind::Channel{..}))>
                <path class="channel-track" pathLength="100" d=move ||path.get() />
                <path class="channel-local" pathLength="100" d=move ||path.get() stroke-dasharray=move ||{let c=channel.get();format!("{} 100",percent(c.1,c.0))} />
                <path class="channel-remote" pathLength="100" d=move ||path.get() stroke-dasharray=move ||{let c=channel.get();let remote=percent(c.2,c.0);format!("0 {} {} 100",100.0-remote,remote)} />
            </Show>
            <Show when=move ||matches!(amounts.get(),Some(EdgeKind::BitcoinPeer))>
                <path class="connection bitcoin-peer-path" d=move ||path.get() />
            </Show>
            <Show when=move ||matches!(amounts.get(),Some(EdgeKind::Holding{..}))>
                <path class="holding-path" d=move ||path.get() />
            </Show>
            <path class="edge-hit" d=move ||path.get() role="button" tabindex="0"
                aria-label=move ||data.get().map(|e|{
                    let items=nodes.get();
                    let name=|id: &str|items.iter().find(|n|n.id==id).map_or_else(||id.to_owned(),|n|if n.is_embedded(){format!("{} in {}",n.name,n.owner)}else{n.name.clone()});
                    format!("Inspect {} to {} {}",name(&e.from),name(&e.to),if matches!(e.kind,EdgeKind::Channel{..}){format!("channel {}",e.lane+1)}else if matches!(e.kind,EdgeKind::BitcoinPeer){"Bitcoin peer connection".into()}else{"holdings".into()})
                })
                on:pointerdown=|event|event.stop_propagation() on:click=move |_|inspect()
                on:keydown=move |event|{if matches!(event.key().as_str(),"Enter"|" "){event.prevent_default();inspect();}} />
        </g>
    }
}
fn percent(value: u64, capacity: u64) -> f64 {
    f64::from(
        u32::try_from(u128::from(value) * 10000 / u128::from(capacity.max(1)))
            .unwrap_or(10000)
            .min(10000),
    ) / 100.0
}
