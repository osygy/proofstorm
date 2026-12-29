//! Invalidation feeds, one set per server, shared by all SSE subscribers.
use crate::cell::Cells;
use kube::{Api, api::ListParams};
use proofstorm_core::Capability;
use proofstorm_kube::{INSTANCE_LABEL, ProofstormComponent};
use proofstorm_view::ObserverStatus;
use std::{
    collections::BTreeMap,
    sync::{Arc, RwLock},
    time::Duration,
};
use tokio::{sync::watch, task::JoinSet};

pub struct Events {
    /// Cells, their components or the receipt collector's state changed.
    pub environment: watch::Receiver<u64>,
    /// The journal changed: an action started, advanced or finished.
    pub activity: watch::Receiver<u64>,
    /// Stops both watchers when dropped.
    _tasks: JoinSet<()>,
}
impl Events {
    pub fn start(cells: Cells, observer: Arc<RwLock<ObserverStatus>>) -> Self {
        let (environment_sender, environment) = watch::channel(0);
        let (activity_sender, activity) = watch::channel(0);
        let mut tasks = JoinSet::new();
        let journal = cells.clone();
        // One pragma on the open database, so it can run often.
        tasks.spawn(async move {
            let read = || {
                journal
                    .store
                    .observation_token(&journal.workspace, &journal.principal)
                    .ok()
            };
            let mut previous = read();
            let mut timer = timer(Duration::from_millis(250));
            loop {
                timer.tick().await;
                notify(&mut previous, read(), &activity_sender);
            }
        });
        tasks.spawn(async move {
            let mut previous = None;
            let mut timer = timer(Duration::from_secs(2));
            loop {
                timer.tick().await;
                let status = observer
                    .read()
                    .ok()
                    .map(|s| (s.state.clone(), s.error.clone()));
                let token = Some((signature(&cells).await, status));
                notify(&mut previous, token, &environment_sender);
            }
        });
        Self {
            environment,
            activity,
            _tasks: tasks,
        }
    }
}

pub(crate) fn timer(period: Duration) -> tokio::time::Interval {
    let mut timer = tokio::time::interval(period);
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    timer
}

fn notify<T: PartialEq>(previous: &mut T, token: T, sender: &watch::Sender<u64>) {
    if *previous != token {
        *previous = token;
        sender.send_modify(|version| *version = version.wrapping_add(1));
    }
}

async fn signature(cells: &Cells) -> Option<String> {
    if cells
        .store
        .authorize(&cells.workspace, &cells.principal, Capability::CellStatus)
        .is_err()
    {
        return None;
    }
    // Metadata from the API server's cache: a resourceVersion moves whenever
    // its object changes, so versions alone say when to refresh. Component
    // statuses live in their own objects.
    let components = Api::<ProofstormComponent>::namespaced(
        cells.runtime.client.clone(),
        &cells.runtime.control_namespace,
    );
    let cached = ListParams::default().match_any();
    let (workspace_cells, components) = tokio::join!(
        cells.runtime.workspace_cells(&cells.workspace),
        tokio::time::timeout(Duration::from_secs(3), components.list_metadata(&cached)),
    );
    let workspace_cells = workspace_cells.ok();
    let keys = workspace_cells.as_ref().map(|list| {
        list.iter()
            .map(|(identity, _)| identity.instance_key.clone())
            .collect::<std::collections::BTreeSet<_>>()
    });
    let versions = workspace_cells.map(|list| {
        list.into_iter()
            .map(|(identity, metadata)| {
                (
                    identity.instance_id,
                    (metadata.resource_version, metadata.generation),
                )
            })
            .collect::<BTreeMap<_, _>>()
    });
    let components = components.ok().and_then(Result::ok).map(|list| {
        list.items
            .into_iter()
            .filter(|object| {
                object
                    .metadata
                    .labels
                    .as_ref()
                    .and_then(|labels| labels.get(INSTANCE_LABEL))
                    .is_some_and(|key| keys.as_ref().is_some_and(|keys| keys.contains(key)))
            })
            .map(|object| (object.metadata.name, object.metadata.resource_version))
            .collect::<BTreeMap<_, _>>()
    });
    versions
        .zip(components)
        .and_then(|v| serde_json::to_string(&v).ok())
}
