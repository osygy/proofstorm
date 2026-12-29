use crate::{
    model::{cpu_quantity, health},
    system::BalancePanel,
};
use leptos::prelude::*;
use proofstorm_core::{ComponentConditionState, ComponentConditionType};
use proofstorm_view::{ComponentView, EnvironmentCell};
#[derive(Clone, Copy)]
pub(crate) struct InspectorExpansion {
    pub selected: RwSignal<String>,
    pub cell: RwSignal<Option<EnvironmentCell>>,
    pub open: RwSignal<std::collections::BTreeSet<(String, String)>>,
}

#[component]
pub(crate) fn InspectorSection(
    title: &'static str,
    summary: Signal<String>,
    children: Children,
) -> impl IntoView {
    let state = expect_context::<InspectorExpansion>();
    let key = move || {
        let cell = state.cell.get().map(|cell| (cell.id, cell.layout_id));
        (
            serde_json::json!([cell, state.selected.get()]).to_string(),
            title.to_owned(),
        )
    };
    let expanded = move || state.open.with(|open| open.contains(&key()));
    view! {
        <section class="inspector-section">
            <button class="inspector-section-toggle" aria-expanded=move || expanded().to_string()
                on:click=move |_| state.open.update(|open| { let key = key(); if !open.remove(&key) { open.insert(key); } })>
                <span class="inspector-section-heading">{title}<span class="inspector-section-chevron" aria-hidden="true">"›"</span></span>
                <span class="inspector-section-summary">{summary}</span>
            </button>
            <div class="inspector-section-body" hidden=move || !expanded()>{children()}</div>
        </section>
    }
}

#[component]
#[allow(
    clippy::needless_pass_by_value,
    reason = "Leptos props own values across reactive view lifetimes"
)]
pub(crate) fn ComponentPanel(
    component: ComponentView,
    cell: EnvironmentCell,
    telemetry: RwSignal<Option<proofstorm_view::SystemView>>,
    selection: String,
) -> impl IntoView {
    if let Some(embedded) = component
        .details
        .as_ref()
        .and_then(|d| {
            d.embedded
                .iter()
                .find(|e| crate::canvas_model::embedded_id(&component.id, &e.id) == selection)
        })
        .cloned()
    {
        let version = embedded.version.unwrap_or_else(|| "Not reported".into());
        return view! {
            <div class=format!("component-panel type-{}",crate::canvas_model::appearance(embedded.kind).0)>
                <span class="eyebrow type-label">{crate::canvas_model::appearance(embedded.kind).1}</span><h3>{embedded.name}</h3><p>"Embedded in "{component.id.clone()}</p>
                <InspectorSection title="Embedded resource" summary=Signal::stored(version.clone())>
                    <div class="version-details"><span>"Version"</span><strong>{version}</strong></div>
                    <p>"Shares its parent’s process and resource usage."</p>
                    {(embedded.kind != proofstorm_core::ComponentKind::Lightning).then(||view!{<p>"Separate runtime health and balances are not reported for this embedded resource."</p>})}
                </InspectorSection>
                <VersionDetails component=component.clone() title="Parent version & build" />
            </div>
        }.into_any();
    }
    let candidate = component
        .details
        .as_ref()
        .is_some_and(|d| d.candidate.is_some());
    view! { <div class=format!("component-panel type-{}",crate::canvas_model::appearance(component.kind).0)><span class="eyebrow type-label">{crate::canvas_model::appearance(component.kind).1}{candidate.then(|| view!{<span class="candidate-chip">"Candidate"</span>})}</span><h3>{component.id.clone()}</h3><p>{crate::canvas_model::implementation_label(&component.implementation).to_owned()}" · "{health(&component)}</p>
        <VersionDetails component=component.clone() />
        <BalancePanel telemetry cell_id=cell.id.clone() component=component.id.clone() />
        {move ||telemetry.with(|system|{
            let usage=system.as_ref().and_then(|system|system.cell(&cell.id));
            crate::readings::memory(usage,&component.id)
        }).map(|memory|view!{<div class="balance-row"><span>"Memory"</span><strong>{memory}</strong></div>})}
    </div> }.into_any()
}
#[component]
pub(crate) fn ComponentDiagnostics(
    component: Signal<ComponentView>,
    cell: Signal<EnvironmentCell>,
) -> impl IntoView {
    let initial_cell = cell.get_untracked();
    let initial_component = component.get_untracked();
    let id = StoredValue::new(initial_component.id.clone());
    let connection = move || {
        let component = component.get();
        let cell = cell.get();
        (component.kind != proofstorm_core::ComponentKind::Mint
            && component
                .endpoints
                .iter()
                .any(|e| e.local_connection_supported))
        .then(|| {
            format!(
                "proofstorm connect {} {} --dir proofstorm-connection",
                cell.handle
                    .as_ref()
                    .map_or(cell.id.as_str(), |h| h.name.as_str()),
                component.id
            )
        })
    };
    let endpoint_summary = crate::connections::summary(
        initial_cell.id.clone(),
        initial_cell.layout_id.clone().unwrap_or_default(),
        initial_component.id.clone(),
        Signal::derive(move || component.get().endpoints.len()),
    );
    let mint_supported = move || {
        let component = component.get();
        component.kind == proofstorm_core::ComponentKind::Mint
            && component
                .endpoints
                .iter()
                .any(|e| e.name == "http" && e.local_connection_supported)
    };
    let health_summary = Signal::derive(move || {
        let component = component.get();
        let ready = component
            .conditions
            .iter()
            .filter(|c| c.state == ComponentConditionState::True)
            .count();
        if component.conditions.is_empty() {
            "No observations".into()
        } else {
            format!("{ready} of {} ready", component.conditions.len())
        }
    });
    let resource_summary = Signal::derive(move || {
        let cell = cell.get();
        if cell.resource_error.is_some() {
            "Unavailable".into()
        } else {
            cell.resources.as_ref().map_or_else(
                || "Not reported".into(),
                |r| {
                    let id = id.get_value();
                    let workloads = r
                        .workloads
                        .iter()
                        .filter(|w| w.component.as_deref() == Some(&id))
                        .count();
                    let storage = r
                        .storage
                        .iter()
                        .filter(|s| s.component.as_deref() == Some(&id))
                        .count();
                    format!(
                        "{workloads} workload{} · {storage} storage volume{}",
                        if workloads == 1 { "" } else { "s" },
                        if storage == 1 { "" } else { "s" }
                    )
                },
            )
        }
    });
    view! {<div class="component-diagnostics">
        <InspectorSection title="Connections" summary=endpoint_summary>
            <Show when=mint_supported>
                <crate::connections::MintConnection cell=initial_cell.id.clone() incarnation=initial_cell.layout_id.clone().unwrap_or_default() component=initial_component.id.clone() />
            </Show>
            <Show when=move || component.get().endpoints.is_empty()><p>"No endpoints"</p></Show>
            {move || component.get().endpoints.into_iter().map(|e| view!{<div class="endpoint"><strong>{e.name}</strong><code>{format!("{}:{}",e.cluster_host,e.port)}</code><small>{format!("{} · {}",e.transport,if e.local_connection_supported {"local connection available"} else {"cluster access"})}</small></div>}).collect_view()}
            {move || connection().map(|command| view! {<small class="inspector-note">"Connect locally"</small><code class="connect-command">{command}</code>})}
        </InspectorSection>
        <InspectorSection title="Health checks" summary=health_summary>
            <Show when=move || component.get().conditions.is_empty()><p>"No observations"</p></Show>
            {move || component.get().conditions.into_iter().map(|c|view!{<div class="condition"><strong>{condition_title(c.condition_type)}</strong><span class="check-state">{match c.state { ComponentConditionState::True => "Ready", ComponentConditionState::False => "Not ready", ComponentConditionState::Unknown => "Unknown" }}</span>{(c.state != ComponentConditionState::True).then(||view!{<p>{c.message}</p>})}</div>}).collect_view()}
        </InspectorSection>
        <InspectorSection title="Resources & limits" summary=resource_summary>
            <Show when=move || cell.get().resource_error.is_some()><p>"Resource requests unavailable."</p></Show>
            {move || cell.get().resources.map(|r| {
                let id = id.get_value();
                view!{<div>{r.workloads.into_iter().filter(|w|w.component.as_deref()==Some(&id)).map(|w|view!{<div class="demand"><strong>{w.name}" × "{w.replicas}</strong>{w.containers.into_iter().map(|c|view!{<small>{c.name}{format!(" · Reserved: {} · Maximum: {}",quantities(&c.requests),quantities(&c.limits))}</small>}).collect_view()}</div>}).collect_view()}{r.storage.into_iter().filter(|s|s.component.as_deref()==Some(&id)).map(|s|view!{<div class="demand"><strong>"Storage · "{s.name}</strong><small>{quantities(&s.requests)}</small></div>}).collect_view()}</div>}
            })}
        </InspectorSection>
    </div>}
}

pub(crate) fn observation_summary(summary: String, unix: i64, failed: bool) -> String {
    let freshness =
        crate::freshness::observation_status(unix, failed, crate::model::OBSERVATION_MAX_AGE);
    if unix <= 0 {
        freshness.label().into()
    } else if freshness == crate::model::Freshness::Live {
        summary
    } else {
        format!("{summary} · {}", freshness.label())
    }
}

fn quantities(values: &std::collections::BTreeMap<String, String>) -> String {
    if values.is_empty() {
        "unspecified".into()
    } else {
        values
            .iter()
            .map(|(k, v)| {
                if k == "cpu" {
                    format!("CPU {}", cpu_quantity(v))
                } else {
                    format!("{k} {v}")
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    }
}
pub(crate) fn time(unix: i64) -> String {
    let seconds = unix.rem_euclid(86400);
    format!(
        "{:02}:{:02}:{:02} UTC",
        seconds / 3600,
        (seconds % 3600) / 60,
        seconds % 60
    )
}

fn condition_title(kind: ComponentConditionType) -> &'static str {
    match kind {
        ComponentConditionType::WorkloadReady => "Workload",
        ComponentConditionType::StorageReady => "Storage",
        ComponentConditionType::CredentialsReady => "Credentials",
        ComponentConditionType::ServiceReady => "Service",
        ComponentConditionType::ProtocolReady => "Protocol",
        ComponentConditionType::DependenciesReady => "Dependencies",
        ComponentConditionType::ComponentReady => "Component",
        ComponentConditionType::ExperimentControllable => "Controls",
    }
}

#[component]
fn VersionDetails(
    component: ComponentView,
    #[prop(default = "Version & build")] title: &'static str,
) -> impl IntoView {
    let requested = component
        .version
        .clone()
        .unwrap_or_else(|| "Catalog default".into());
    let Some(details) = component.details else {
        return view! {
            <InspectorSection title summary=Signal::stored(requested.clone())>
                <div class="version-details"><span>"Requested"</span><strong>{requested}</strong></div>
            </InspectorSection>
        }
        .into_any();
    };
    let implementation =
        crate::canvas_model::implementation_label(&component.implementation).to_owned();
    let proofstorm_view::ComponentDetails {
        resolved_version: resolved,
        observed_version: observed,
        image,
        adapter_version,
        source_commit,
        repository,
        candidate,
        release_artifact,
        unverified_native_overrides: flags,
        ..
    } = details;
    let is_candidate = candidate.is_some();
    let proofstorm_view::CandidateOrigin {
        id,
        base_version: base,
        pull_request_url,
        upstream,
        platform,
    } = candidate.unwrap_or_default();
    let confirmed = observed.as_ref() == Some(&resolved);
    let origin = match (&base, is_candidate) {
        (Some(base), true) => format!("Candidate {id} · based on {base}"),
        (None, true) => format!("Candidate {id}"),
        _ if release_artifact.is_some() => format!("Release {resolved} · verified"),
        _ => resolved.clone(),
    };
    let summary = match &observed {
        _ if confirmed => origin,
        Some(version) => format!("{origin} · {version} running"),
        None => format!("{origin} · unconfirmed"),
    };
    let repository = repository.map(|url| {
        let link = url.trim_end_matches(".git").to_owned();
        let name = without_scheme(&link);
        let name = name.strip_prefix("github.com/").unwrap_or(name).to_owned();
        (link, name)
    });
    // A candidate may come from any repository that descends from the
    // implementation's own; say so when it is not that repository.
    let other_repository = upstream.filter(|upstream| {
        repository
            .as_ref()
            .is_some_and(|(_, name)| !name.eq_ignore_ascii_case(upstream))
    });
    let release_host = release_artifact
        .as_deref()
        .and_then(|url| without_scheme(url).split('/').next().map(str::to_owned));
    let program = match component.kind {
        proofstorm_core::ComponentKind::Bitcoin => "bitcoind",
        proofstorm_core::ComponentKind::Mint => "the mint",
        _ => "the component",
    };
    let policy = proofstorm_core::native_settings::capability(&component.implementation)
        .and_then(|capability| serde_json::to_value(capability).ok())
        .and_then(|name| name.as_str().map(str::to_owned))
        .unwrap_or_else(|| "native config override".into());
    let short_image = short_image(&image);
    let requested = component.version.filter(|version| version != &resolved);
    view! {
        <InspectorSection title summary=Signal::stored(summary)>
        <div class="build-group">
            <h4>"Source"</h4>
            {repository.map(|(link, name)| view!{<div class="build-row"><a href=link target="_blank" rel="noopener noreferrer">{name}" ↗"</a></div>})}
            {other_repository.map(|upstream| view!{<p class="build-note">{format!("Not {upstream}. Accepted because it descends from {upstream}.")}</p>})}
            {source_commit.map(|commit| {
                let short: String = commit.chars().take(7).collect();
                view!{<div class="build-row"><span>"Commit"</span><code title=commit.clone()>{short}</code><crate::catalog::CopyText text=commit label="Copy" /></div>}
            })}
            {pull_request_url.map(|url| view!{<div class="build-row"><a href=url target="_blank" rel="noopener noreferrer">"Pull request ↗"</a></div>})}
            {release_host.map(|host| view!{<p class="build-note">{format!("Upstream release from {host}, checked against its pinned checksum.")}</p>})}
        </div>
        {base.map(|base| view!{
            <div class="build-group">
                <h4>"Treated as"</h4>
                <div class="build-row"><strong>{format!("{implementation} {base}")}</strong></div>
                <p class="build-note">{format!("Uses {base}’s compatibility rules. Not checked for this build.")}</p>
            </div>
        })}
        <div class="build-group">
            <h4>"Extra flags"{(!flags.is_empty()).then(|| view!{<span class="unverified-tag">"Unverified"</span>})}</h4>
            {if flags.is_empty() {
                view!{<p class="build-note">"None"</p>}.into_any()
            } else {
                view!{
                    {flags.into_iter().map(|flag| view!{<code class="build-flag">{flag}</code>}).collect_view()}
                    <p class="build-note">{format!("Passed straight to {program}. Proofstorm doesn’t check what they do. Allowed by the cell’s {policy} policy.")}</p>
                }.into_any()
            }}
        </div>
        <div class="build-group">
            <h4>"Build"</h4>
            <div class="version-details">
                <span>"Running"</span><strong>{if confirmed { "Confirmed".to_owned() } else { observed.unwrap_or_else(|| "Not confirmed".to_owned()) }}</strong>
                {(!confirmed).then(|| view!{<span>"Resolved"</span><strong>{resolved}</strong>})}
                {requested.map(|requested| view!{<span>"Requested"</span><strong>{requested}</strong>})}
                {platform.map(|platform| view!{<span>"Built for"</span><strong>{platform}</strong>})}
                <span>"Adapter"</span><strong>{adapter_version}</strong>
            </div>
            <div class="build-row"><span>"Image"</span><crate::catalog::CopyText text=image.clone() label="Copy" /></div><code class="build-image" title=image>{short_image}</code>
        </div>
        </InspectorSection>
    }
    .into_any()
}

fn without_scheme(url: &str) -> &str {
    url.split_once("://").map_or(url, |(_, rest)| rest)
}

/// `name@sha256:4be1…9c02` from a full image reference.
fn short_image(image: &str) -> String {
    let name = image.rsplit('/').next().unwrap_or(image);
    name.split_once('@').map_or_else(
        || name.to_owned(),
        |(name, digest)| format!("{name}@{}", crate::board_model::short_hash(digest)),
    )
}
