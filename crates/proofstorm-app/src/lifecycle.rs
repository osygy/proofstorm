//! Shared lifecycle reconciliation. Only successful, exact absence checks permit purge.
use crate::{Error, Runtime};
use k8s_openapi::api::core::v1::{ConfigMap, Namespace};
use kube::{
    Api, ResourceExt,
    api::{DeleteParams, ListParams, Preconditions},
};
use proofstorm_core::{
    Capability, CellInstance, CellInstanceStatus, OperationPhase, PublishedRevision,
};
use proofstorm_kube::ProofstormCell;
use proofstorm_store::{LifecycleGuard, RuntimeBinding, Store, StoreError};
use std::{path::PathBuf, time::Duration};

/// Wait up to a minute for another lifecycle transition (create, edit, close).
/// Image pulls happen before the guard, so transitions under it are short.
pub async fn guard(store: &Store) -> Result<LifecycleGuard, Error> {
    for _ in 0..1200 {
        if let Some(guard) = store.try_lifecycle_guard()? {
            return Ok(guard);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Err(Error::problem(
        "lifecycle_busy",
        "Another cell lifecycle transition is in progress; retry this request",
    ))
}
async fn identity(runtime: &Runtime) -> Result<RuntimeBinding, Error> {
    let ns = Api::<Namespace>::all(runtime.client.clone())
        .get("kube-system")
        .await?;
    let uid = ns.uid().ok_or_else(|| {
        Error::problem(
            "cluster_identity_missing",
            "Kubernetes did not return its namespace UID; no cleanup performed",
        )
    })?;
    Ok(RuntimeBinding {
        source: format!("{}:{}", runtime.cluster_source, runtime.control_namespace),
        cluster_uid: uid,
        resource_uid: None,
    })
}
fn mismatch() -> Error {
    Error::problem(
        "stale_incarnation",
        "This runtime does not match the recorded cell incarnation; read the current cell and replan",
    )
}

/// Check the cluster binding before a lifecycle write revokes authority or deletes anything.
pub(crate) async fn validate_runtime(
    runtime: &Runtime,
    store: &Store,
    instance: &CellInstance,
) -> Result<(), Error> {
    let current = identity(runtime).await?;
    if store.runtime_binding(instance)?.is_some_and(|binding| {
        binding.source != current.source || binding.cluster_uid != current.cluster_uid
    }) {
        return Err(Error::problem(
            "cell_cluster_mismatch",
            "This cell belongs to another cluster; select its context before changing it",
        ));
    }
    Ok(())
}

/// Caller holds the lifecycle guard across reconciliation and subsequent creation.
/// Returns true when an old instance was purged. A never-materialized intent is retained.
pub async fn reconcile_name(
    runtime: &Runtime,
    store: &Store,
    workspace: &str,
    principal: &str,
    id: &str,
) -> Result<bool, Error> {
    store.authorize(workspace, principal, Capability::CellStatus)?;
    let instance = match store.instance(workspace, principal, id) {
        Ok(i) => i,
        Err(StoreError::NotFound { .. }) => {
            identity(runtime).await?;
            store.purge_unmaterialized_handle(workspace, id)?;
            return Ok(false);
        }
        Err(e) => return Err(e.into()),
    };
    let mut current = identity(runtime).await?;
    let binding = store.runtime_binding(&instance)?;
    if binding.as_ref().is_some_and(|b| b.source != current.source) {
        return Err(Error::problem(
            "cell_cluster_mismatch",
            "This name is tracked in another cluster context; select that context or use a separate workspace/database",
        ));
    }
    let api = Api::<ProofstormCell>::namespaced(runtime.client.clone(), &runtime.control_namespace);
    // Identity and uid are all the sweep needs: never fetch the cell's status.
    if let Some(cell) = api.get_metadata_opt(&instance.resource_name).await? {
        if proofstorm_kube::cell_identity(&cell.metadata)
            != Some(proofstorm_kube::CellIdentity {
                workspace_id: workspace.to_owned(),
                instance_id: instance.id.clone(),
                instance_key: instance.instance_key.clone(),
            })
        {
            return Err(mismatch());
        }
        current.resource_uid = cell.uid();
        if current.resource_uid.is_none() {
            return Err(mismatch());
        }
        // Every write wakes the open GUIs, so an unchanged binding is left alone.
        if binding.as_ref() != Some(&current) {
            store.bind_runtime(&instance, &current)?;
        }
        return Ok(false);
    }
    // A Pending pod still has a CR. Only a CR that has never been created is an intent.
    if binding
        .as_ref()
        .is_some_and(|b| b.resource_uid.is_none() && b.cluster_uid == current.cluster_uid)
        && !store.update_state(workspace, principal, id)?.closing
    {
        return Ok(false);
    }
    runtime.verify_absent(instance.clone()).await?;
    remove_receipts(runtime, &instance, binding.as_ref()).await?;
    save_history(store, &instance)?;
    store.purge_cell(&instance)?;
    Ok(true)
}

/// Where a removed cell's history file is saved: `<cell>-<instance_id>.json`
/// (`<instance_id>.json` for an unnamed cell) in the store's history
/// directory. None for an in-memory store.
pub fn history_file(
    store: &Store,
    name: &str,
    instance_id: &str,
) -> Result<Option<PathBuf>, Error> {
    let file = if name == instance_id {
        format!("{instance_id}.json")
    } else {
        format!("{name}-{instance_id}.json")
    };
    Ok(store
        .history_directory()?
        .map(|directory| directory.join(file)))
}

/// Save the cell's whole activity, the same file `storm export` writes, just
/// before the purge. The runtime is verified gone, so an action still in
/// flight can never finish: record it cancelled first so the file is not cut
/// short. A failed write stops the removal; retrying writes it again.
/// Lifecycle only: call it after the runtime is verified gone. Returns the
/// file, or None for an in-memory store.
pub fn save_history(store: &Store, instance: &CellInstance) -> Result<Option<PathBuf>, Error> {
    let workspace = &instance.workspace_id;
    for operation in store.active_operations(workspace, &instance.id)? {
        crate::journal::record(
            store,
            workspace,
            &operation,
            OperationPhase::Cancelled,
            serde_json::json!({"code":"cell_removed_without_runtime_result",
                "message":"the cell's runtime was verified gone before a terminal result was observed",
                "cleanup_verified":true}),
        )?;
    }
    let (name, export) = store.history_export(instance)?;
    let Some(path) = history_file(store, &name, &instance.id)? else {
        return Ok(None);
    };
    let failed = |error: std::io::Error| {
        Error::problem(
            "history_write_failed",
            format!(
                "Could not save the cell's activity to {}: {error}. Nothing was removed; free space or fix permissions, then remove the cell again",
                path.display()
            ),
        )
    };
    if let Some(directory) = path.parent() {
        std::fs::create_dir_all(directory).map_err(failed)?;
    }
    crate::cell::write_export(&path, &export.bundle).map_err(failed)?;
    Ok(Some(path))
}

/// Existing desired revisions are resumable; deleted cells are not resurrected by retries.
pub async fn materialize_locked(
    runtime: &Runtime,
    store: &Store,
    instance: CellInstance,
    revision: PublishedRevision,
) -> Result<CellInstanceStatus, Error> {
    let mut binding = identity(runtime).await?;
    store.bind_runtime(&instance, &binding)?;
    store.record_plan_use(&instance, None)?;
    let status = runtime.materialize(instance.clone(), revision).await?;
    let resource =
        Api::<ProofstormCell>::namespaced(runtime.client.clone(), &runtime.control_namespace)
            .get(&instance.resource_name)
            .await?;
    binding.resource_uid = resource.uid();
    if binding.resource_uid.is_none() {
        return Err(mismatch());
    }
    store.bind_runtime(&instance, &binding)?;
    Ok(status)
}

#[allow(
    clippy::too_many_arguments,
    reason = "shared creation entry point binds runtime, identity, revision, and retry context"
)]
pub async fn materialize(
    runtime: &Runtime,
    store: &Store,
    workspace: &str,
    principal: &str,
    id: &str,
    revision: &str,
    key: &str,
    plan: Option<&str>,
) -> Result<CellInstanceStatus, Error> {
    store.authorize(workspace, principal, Capability::CellMaterialize)?;
    let _guard = guard(store).await?;
    reconcile_name(runtime, store, workspace, principal, id).await?;
    if let Some(plan) = plan {
        store.read_draft(workspace, principal, plan)?;
    }
    let instance = store.materialize(workspace, principal, id, revision, key)?;
    store.record_plan_use(&instance, plan)?;
    let revision =
        store.revision_for_materialize(workspace, principal, &instance.revision_digest)?;
    materialize_locked(runtime, store, instance, revision).await
}

/// A bounded page per tick; errors never become an empty inventory or a purge decision.
pub async fn sweep(
    runtime: &Runtime,
    store: &Store,
    workspace: &str,
    principal: &str,
    cursor: &str,
) -> Result<String, Error> {
    store.authorize(workspace, principal, Capability::CellStatus)?;
    let Some(_guard) = store.try_lifecycle_guard()? else {
        return Ok(cursor.into());
    };
    // Establish that the selected cluster is reachable before touching any record.
    identity(runtime).await?;
    let (entries, next) = store.environment_entries(workspace, principal, cursor, 20)?;
    let mut failure = None;
    for entry in entries {
        match tokio::time::timeout(
            Duration::from_secs(3),
            reconcile_name(runtime, store, workspace, principal, &entry.id),
        )
        .await
        {
            Ok(Err(e))
                if e.details
                    .as_ref()
                    .is_some_and(|d| d["code"] == "cell_cluster_mismatch") => {}
            Ok(Ok(_)) => {}
            Ok(Err(error)) => {
                failure.get_or_insert(error);
            }
            Err(_) => {
                failure.get_or_insert(Error::failure(
                    "Lifecycle reconciliation timed out; records retained",
                    Some(serde_json::json!({"code":"runtime_failure"})),
                ));
            }
        }
    }
    let next = next.unwrap_or_default();
    if let Some(mut error) = failure {
        error.details.get_or_insert_with(|| serde_json::json!({}))["next_cursor"] =
            serde_json::json!(next);
        return Err(error);
    }
    Ok(next)
}

async fn remove_receipts(
    runtime: &Runtime,
    instance: &CellInstance,
    binding: Option<&RuntimeBinding>,
) -> Result<(), Error> {
    let api = Api::<ConfigMap>::namespaced(runtime.client.clone(), &runtime.control_namespace);
    // Namespace deletion collects cell workloads. Snapshots normally disappear via owner GC;
    // remove only exact recorded owners, plus the controller's verified teardown receipt.
    let receipt_name = format!("proofstorm-teardown-{}", instance.instance_key);
    let owned = |metadata: &kube::api::ObjectMeta| {
        metadata.owner_references.iter().flatten().any(|owner| {
            owner.kind == "ProofstormCell"
                && owner.name == instance.resource_name
                && binding.and_then(|b| b.resource_uid.as_deref()) == Some(owner.uid.as_str())
        })
    };
    let removable = |map: &ConfigMap| {
        let receipt = map.name_any() == receipt_name
            && map.data.as_ref().is_some_and(|d| {
                d.get("instanceNamespace")
                    == Some(&proofstorm_kube::instance_namespace(&instance.instance_key))
                    && d.get("verifiedAbsent").is_some_and(|v| v == "true")
            });
        owned(&map.metadata) || receipt
    };
    // Metadata picks the candidates, so revision payloads are never listed;
    // only the candidates are read in full.
    let mut maps = Vec::new();
    for candidate in api.list_metadata(&ListParams::default()).await? {
        if (owned(&candidate.metadata) || candidate.name_any() == receipt_name)
            && let Some(map) = api.get_opt(&candidate.name_any()).await?
            && removable(&map)
        {
            maps.push(map);
        }
    }
    for mut map in maps {
        let mut attempts = 0;
        loop {
            let uid = map.uid().ok_or_else(mismatch)?;
            match api
                .delete(
                    &map.name_any(),
                    &DeleteParams {
                        preconditions: Some(Preconditions {
                            uid: Some(uid),
                            resource_version: map.resource_version(),
                        }),
                        ..Default::default()
                    },
                )
                .await
            {
                Ok(_) => break,
                Err(kube::Error::Api(e)) if e.code == 404 => break,
                // Owner GC or the controller rewrote the map after the list.
                // Decide again from the current object instead of failing teardown.
                Err(kube::Error::Api(e)) if e.code == 409 && attempts < 5 => {
                    attempts += 1;
                    match api.get_opt(&map.name_any()).await? {
                        Some(current) if removable(&current) => map = current,
                        _ => break,
                    }
                }
                Err(e) => return Err(e.into()),
            }
        }
    }
    Ok(())
}
