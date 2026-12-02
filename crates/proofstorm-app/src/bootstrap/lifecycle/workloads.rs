//! Preserve controller identities and replica intent while giving pods normal termination grace.
use super::super::{controller_state::controller_state, kube, progress::Progress};
use crate::installation::Installation;
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
    time::{Duration, Instant},
};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Workload {
    kind: String,
    namespace: String,
    name: String,
    uid: String,
    pub replicas: u32,
    pub persistent: bool,
    selector: BTreeMap<String, String>,
}

/// Marks a kubectl request that failed, as opposed to a refusal made here.
#[derive(Debug)]
struct ApiRequest;

impl std::fmt::Display for ApiRequest {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Kubernetes API request failed")
    }
}

fn kubectl(installation: &Installation, args: &[&str]) -> Result<String> {
    kube(installation, args).context(ApiRequest)
}

/// Right after the runtime starts, the API can drop a request even once it
/// reports ready. Retry failed requests until the transition's deadline;
/// refusals made here (a replaced workload, replicas changed elsewhere) fail
/// at once.
async fn steady<T>(deadline: Instant, mut attempt: impl FnMut() -> Result<T>) -> Result<T> {
    loop {
        match attempt() {
            Err(error)
                if error.downcast_ref::<ApiRequest>().is_some() && Instant::now() < deadline =>
            {
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            result => return result,
        }
    }
}

fn get(installation: &Installation, args: &[&str]) -> Result<Value> {
    let mut args = args.to_vec();
    args.extend(["-o", "json"]);
    serde_json::from_str(&kubectl(installation, &args)?).map_err(Into::into)
}

fn items(value: &Value) -> Result<&Vec<Value>> {
    value["items"]
        .as_array()
        .context("runtime inventory has no items")
}

fn snapshot(value: &Value) -> Result<Workload> {
    let field = |pointer| -> Result<String> {
        Ok(value
            .pointer(pointer)
            .and_then(Value::as_str)
            .context("workload identity missing")?
            .into())
    };
    ensure!(
        matches!(value["kind"].as_str(), Some("Deployment" | "StatefulSet")),
        "unsupported workload kind"
    );
    ensure!(
        value
            .pointer("/spec/persistentVolumeClaimRetentionPolicy/whenScaled")
            .is_none_or(|v| v != "Delete"),
        "workload deletes storage when scaled down; refusing suspension"
    );
    let selector: BTreeMap<String, String> =
        serde_json::from_value(value["spec"]["selector"]["matchLabels"].clone())?;
    ensure!(
        !selector.is_empty()
            && value["spec"]["selector"]["matchExpressions"]
                .as_array()
                .is_none_or(Vec::is_empty),
        "unsupported workload selector"
    );
    Ok(Workload {
        kind: field("/kind")?,
        namespace: field("/metadata/namespace")?,
        name: field("/metadata/name")?,
        uid: field("/metadata/uid")?,
        replicas: value["spec"]["replicas"].as_u64().unwrap_or(1).try_into()?,
        persistent: value["spec"]["volumeClaimTemplates"]
            .as_array()
            .is_some_and(|claims| !claims.is_empty())
            || value["spec"]["template"]["spec"]["volumes"]
                .as_array()
                .is_some_and(|volumes| {
                    volumes
                        .iter()
                        .any(|volume| !volume["persistentVolumeClaim"].is_null())
                }),
        selector,
    })
}

pub(super) async fn controller(installation: &Installation, deadline: Instant) -> Result<Workload> {
    steady(deadline, || {
        snapshot(&get(
            installation,
            &[
                "get",
                "deployment/proofstormd",
                "-n",
                crate::config::DEFAULT_NAMESPACE,
            ],
        )?)
    })
    .await
}

pub(super) async fn inventory(
    installation: &Installation,
    deadline: Instant,
) -> Result<Vec<Workload>> {
    let value = steady(deadline, || {
        get(
            installation,
            &[
                "get",
                "deployments,statefulsets",
                "-A",
                "-l",
                proofstorm_kube::INSTANCE_LABEL,
            ],
        )
    })
    .await?;
    items(&value)?.iter().map(snapshot).collect()
}

/// One read of some workloads and their pods: a single list call per namespace
/// rather than two calls per workload, so a poll stays quick with many cells
/// (PS-59: 57 workloads took most of a 300 s start).
struct Observed(BTreeMap<String, Vec<Value>>);

impl Observed {
    fn read(installation: &Installation, workloads: &[Workload]) -> Result<Self> {
        let namespaces = workloads
            .iter()
            .map(|workload| workload.namespace.as_str())
            .collect::<BTreeSet<_>>();
        let mut found = BTreeMap::new();
        for namespace in namespaces {
            let list = get(
                installation,
                &["get", "deployments,statefulsets,pods", "-n", namespace],
            )?;
            found.insert(namespace.to_owned(), items(&list)?.clone());
        }
        Ok(Self(found))
    }

    fn in_namespace<'a>(&'a self, workload: &Workload) -> impl Iterator<Item = &'a Value> {
        self.0.get(&workload.namespace).into_iter().flatten()
    }

    /// The workload's object, refusing one that was replaced. A missing one is
    /// retried like a failed request, as a direct read would be.
    fn object(&self, workload: &Workload) -> Result<&Value> {
        let value = self
            .in_namespace(workload)
            .find(|value| {
                value["kind"] == workload.kind.as_str()
                    && value["metadata"]["name"] == workload.name.as_str()
            })
            .ok_or_else(|| {
                anyhow::anyhow!("workload {} was not found", workload.name).context(ApiRequest)
            })?;
        ensure!(
            value["metadata"]["uid"] == workload.uid.as_str(),
            "workload {} was replaced; refusing to change it",
            workload.name
        );
        Ok(value)
    }

    /// Pods the workload's selector matches, terminating ones included.
    fn pods<'a>(&'a self, workload: &'a Workload) -> impl Iterator<Item = &'a Value> {
        self.in_namespace(workload).filter(move |value| {
            value["kind"] == "Pod"
                && workload
                    .selector
                    .iter()
                    .all(|(key, label)| value["metadata"]["labels"][key.as_str()] == label.as_str())
        })
    }
}

/// Read `workloads` and check that none was replaced.
fn observe(installation: &Installation, workloads: &[Workload]) -> Result<Observed> {
    let observed = Observed::read(installation, workloads)?;
    for workload in workloads {
        observed.object(workload)?;
    }
    Ok(observed)
}

/// Scale each workload to `replicas(workload)`. One read covers them all, and a
/// retry re-reads, so a patch that landed though its reply was lost now reads
/// as already scaled.
pub(super) async fn scale_all(
    installation: &Installation,
    workloads: &[Workload],
    replicas: impl Fn(&Workload) -> u32,
    deadline: Instant,
) -> Result<()> {
    steady(deadline, || {
        let observed = observe(installation, workloads)?;
        for workload in workloads {
            patch_replicas(
                installation,
                workload,
                observed.object(workload)?,
                replicas(workload),
            )?;
        }
        Ok(())
    })
    .await
}

pub(super) async fn scale(
    installation: &Installation,
    workload: &Workload,
    replicas: u32,
    deadline: Instant,
) -> Result<()> {
    scale_all(
        installation,
        std::slice::from_ref(workload),
        |_| replicas,
        deadline,
    )
    .await
}

fn patch_replicas(
    installation: &Installation,
    workload: &Workload,
    value: &Value,
    replicas: u32,
) -> Result<()> {
    let current = value["spec"]["replicas"].as_u64().unwrap_or(1);
    ensure!(
        current == 0 || current == u64::from(workload.replicas),
        "workload replicas changed outside this transition"
    );
    if current == u64::from(replicas) {
        return Ok(());
    }
    // Test immutable identity and prior replicas in the same API operation as the write.
    let patch = json!([
        {"op":"test","path":"/metadata/uid","value":workload.uid},
        {"op":"test","path":"/spec/replicas","value":current},
        {"op":"replace","path":"/spec/replicas","value":replicas}
    ])
    .to_string();
    kubectl(
        installation,
        &[
            "patch",
            &format!("{}/{}", workload.kind, workload.name),
            "-n",
            &workload.namespace,
            "--type=json",
            "-p",
            &patch,
        ],
    )?;
    Ok(())
}

/// One poll of a wait: done, or how far it has come and what it is waiting for.
enum Poll<P, R> {
    Done(R),
    Waiting(P, String),
}

/// Poll until done (PS-69). A failed API read counts as no progress and a
/// refusal fails at once; the wait gives up only once `window` passes with no
/// new best position, so a slow transition that keeps moving never times out.
async fn until<P: PartialOrd, R>(
    window: Duration,
    mut poll: impl FnMut() -> Result<Poll<P, R>>,
) -> Result<R> {
    let mut progress = Progress::new(window);
    let mut waiting = String::from("Kubernetes hasn't answered yet");
    loop {
        let now = Instant::now();
        match poll() {
            Ok(Poll::Done(result)) => return Ok(result),
            Ok(Poll::Waiting(position, what)) => {
                progress.observe(now, position);
                waiting = what;
            }
            Err(error) if error.downcast_ref::<ApiRequest>().is_some() => {}
            Err(error) => return Err(error),
        }
        ensure!(
            !progress.stalled(now),
            "no progress for {} s: {waiting}; raise --timeout to wait longer",
            window.as_secs()
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// A few names, so a long list stays readable.
fn sample(names: &[String]) -> String {
    let mut text = names.iter().take(3).cloned().collect::<Vec<_>>().join(", ");
    if names.len() > 3 {
        text.push_str(", …");
    }
    text
}

pub(super) async fn wait_scheduled(
    installation: &Installation,
    workloads: &[Workload],
    window: Duration,
) -> Result<()> {
    until(window, || {
        let observed = observe(installation, workloads)?;
        let unplaced = workloads
            .iter()
            .filter(|workload| workload.replicas > 0)
            .filter(|workload| {
                observed
                    .pods(workload)
                    .filter(|pod| {
                        pod["metadata"]["deletionTimestamp"].is_null()
                            && pod["spec"]["nodeName"]
                                .as_str()
                                .is_some_and(|node| !node.is_empty())
                    })
                    .count()
                    != workload.replicas as usize
            })
            .map(|workload| format!("{}/{}", workload.namespace, workload.name))
            .collect::<Vec<_>>();
        Ok(if unplaced.is_empty() {
            Poll::Done(())
        } else {
            Poll::Waiting(
                Reverse(unplaced.len()),
                format!(
                    "{} persistent services aren't on their storage nodes yet ({})",
                    unplaced.len(),
                    sample(&unplaced)
                ),
            )
        })
    })
    .await
}

pub(super) async fn wait_api(installation: &Installation, window: Duration) -> Result<()> {
    until(window, || {
        Ok(if kube(installation, &["get", "--raw=/readyz"]).is_ok() {
            Poll::Done(())
        } else {
            Poll::Waiting(0, "Kubernetes is not ready".into())
        })
    })
    .await
}

pub(super) async fn wait_stopped(
    installation: &Installation,
    workloads: &[Workload],
    window: Duration,
) -> Result<()> {
    until(window, || {
        let observed = observe(installation, workloads)?;
        let remaining = workloads
            .iter()
            .flat_map(|workload| {
                observed.pods(workload).map(|pod| {
                    format!(
                        "{}/{}",
                        workload.namespace,
                        pod["metadata"]["name"].as_str().unwrap_or("pod")
                    )
                })
            })
            .collect::<Vec<_>>();
        Ok(if remaining.is_empty() {
            Poll::Done(())
        } else {
            Poll::Waiting(
                Reverse(remaining.len()),
                format!(
                    "{} pods are still shutting down ({}); no forced pod deletion was performed",
                    remaining.len(),
                    sample(&remaining)
                ),
            )
        })
    })
    .await
}

fn idle(value: &Value) -> bool {
    matches!(
        value["status"]["phase"].as_str(),
        Some("Succeeded" | "Failed" | "Cancelled" | "succeeded" | "failed" | "cancelled")
    )
}

fn cell_settled(cell: &Value) -> bool {
    let desired = cell["metadata"]["annotations"][crate::updates::GENERATION]
        .as_str()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(1);
    cell["metadata"]["deletionTimestamp"].is_null()
        && !matches!(
            cell["status"]["phase"].as_str(),
            Some("Closing" | "CleanupBlocked")
        )
        && cell["status"]["observedDesiredGeneration"].as_u64() == Some(desired)
}

pub(super) async fn drain(installation: &Installation, window: Duration) -> Result<()> {
    until(window, || {
        let actions = get(
            installation,
            &[
                "get",
                "proofstormcellactions,proofstormcandidatebuilds",
                "-n",
                crate::config::DEFAULT_NAMESPACE,
            ],
        )?;
        let cells = get(
            installation,
            &[
                "get",
                "proofstormcells",
                "-n",
                crate::config::DEFAULT_NAMESPACE,
            ],
        )?;
        let pods = get(installation, &["get", "pods", "-A"])?;
        let unsettled = items(&cells)?.iter().filter(|cell| !cell_settled(cell)).count();
        let jobs = items(&pods)?
            .iter()
            .filter(|pod| {
                pod["metadata"]["ownerReferences"]
                    .as_array()
                    .is_some_and(|owners| owners.iter().any(|owner| owner["kind"] == "Job"))
                    && !matches!(
                        pod["status"]["phase"].as_str(),
                        Some("Succeeded" | "Failed")
                    )
            })
            .count();
        let active = items(&actions)?.iter().filter(|action| !idle(action)).count();
        Ok(if unsettled + jobs + active == 0 {
            Poll::Done(())
        } else {
            Poll::Waiting(
                Reverse(unsettled + jobs + active),
                format!(
                    "{active} operations, {jobs} jobs and {unsettled} cell edits are still active; they were not cancelled"
                ),
            )
        })
    })
    .await
}

fn ready(workload: &Workload, value: &Value) -> bool {
    value["spec"]["replicas"].as_u64() == Some(u64::from(workload.replicas))
        && (workload.replicas == 0
            || (value["status"]["observedGeneration"] == value["metadata"]["generation"]
                && value["status"]["readyReplicas"].as_u64() == Some(u64::from(workload.replicas))))
}

/// Wait for the controller and the restored cell services. The controller must
/// become ready, and fails the transition only if it stops progressing (PS-59,
/// PS-69). Cell services are best effort: once they stop progressing they are
/// returned as unready rather than failing.
pub(super) async fn wait_ready(
    installation: &Installation,
    saved: Option<&[Workload]>,
    window: Duration,
) -> Result<Vec<String>> {
    let expected = serde_json::from_slice::<Value>(&std::fs::read(
        installation.home.join("deployment-inputs.json"),
    )?)?;
    ensure!(
        expected["installation_id"] == installation.id && expected["image"].is_string(),
        "deployment identity missing or changed"
    );
    let current;
    let workloads = if let Some(saved) = saved {
        saved
    } else {
        current = inventory(installation, Instant::now() + window).await?;
        &current
    };
    let mut controller = Progress::new(window);
    let mut services = Progress::new(window);
    loop {
        let now = Instant::now();
        let (controller_ready, controller_detail) = match controller_state(installation, &expected)
        {
            Ok(state) => {
                if let Some(definite) = state.definite {
                    bail!("controller can't start: {definite}");
                }
                controller.observe(now, state.position);
                (state.ready, state.detail)
            }
            Err(error) => (
                false,
                format!("the Kubernetes API couldn't be read: {error:#}"),
            ),
        };
        let unready = match observe(installation, workloads) {
            Ok(observed) => {
                let unready = workloads
                    .iter()
                    .filter(|workload| {
                        !observed
                            .object(workload)
                            .is_ok_and(|value| ready(workload, value))
                    })
                    .map(|workload| format!("{}/{}", workload.namespace, workload.name))
                    .collect::<Vec<_>>();
                services.observe(now, Reverse(unready.len()));
                Some(unready)
            }
            Err(error) if error.downcast_ref::<ApiRequest>().is_some() => None,
            Err(error) => return Err(error),
        };
        if controller_ready
            && let Some(unready) = &unready
            && (unready.is_empty() || services.stalled(now))
        {
            // Restoration succeeded. Let clients diagnose unhealthy services instead
            // of trapping the operator behind the suspension admission gate.
            return Ok(unready.clone());
        }
        ensure!(
            controller_ready || !controller.stalled(now),
            "controller made no progress for {} s: {controller_detail}",
            window.as_secs()
        );
        ensure!(
            unready.is_some() || !services.stalled(now),
            "cell services couldn't be read for {} s",
            window.as_secs()
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dropped() -> anyhow::Error {
        anyhow::anyhow!("kubectl failed (exit status: 1); check Docker/network access and retry")
            .context(ApiRequest)
    }

    #[tokio::test]
    async fn failed_api_requests_retry_until_the_deadline_and_refusals_fail_at_once() {
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut attempts = 0;
        let value = steady(deadline, || {
            attempts += 1;
            if attempts < 3 {
                Err(dropped())
            } else {
                Ok(attempts)
            }
        })
        .await
        .unwrap();
        assert_eq!(value, 3);

        let mut refusals = 0;
        let refused = steady(deadline, || -> Result<()> {
            refusals += 1;
            anyhow::bail!("workload chain was replaced; refusing to change it")
        })
        .await
        .unwrap_err();
        assert_eq!(refusals, 1);
        assert!(refused.to_string().contains("was replaced"));

        let mut late = 0;
        let expired = steady(Instant::now(), || -> Result<()> {
            late += 1;
            Err(dropped())
        })
        .await
        .unwrap_err();
        assert_eq!(late, 1);
        assert!(format!("{expired:#}").contains("check Docker/network access"));
    }

    #[tokio::test]
    async fn waits_outlast_their_window_while_moving_and_stall_only_in_silence() {
        let window = Duration::from_millis(800);
        // Four polls over 1.5 s, each further along: longer than the window, never stalled.
        let mut polls = 0;
        let done = until(window, || {
            polls += 1;
            Ok(if polls == 4 {
                Poll::Done(polls)
            } else {
                Poll::Waiting(polls, "moving".into())
            })
        })
        .await
        .unwrap();
        assert_eq!(done, 4);
        // Failed reads are no progress; the stall names what it was waiting for.
        let mut first = true;
        let stalled = until(window, || -> Result<Poll<u8, ()>> {
            if std::mem::take(&mut first) {
                Ok(Poll::Waiting(1, "3 pods are still shutting down".into()))
            } else {
                Err(dropped())
            }
        })
        .await
        .unwrap_err()
        .to_string();
        assert!(
            stalled.contains("no progress for") && stalled.contains("3 pods"),
            "{stalled}"
        );
        // A refusal fails at once, however long the window.
        let mut refusals = 0;
        let refused = until(Duration::from_secs(60), || -> Result<Poll<u8, ()>> {
            refusals += 1;
            anyhow::bail!("workload chain was replaced; refusing to change it")
        })
        .await
        .unwrap_err();
        assert_eq!(refusals, 1);
        assert!(refused.to_string().contains("was replaced"));
    }

    #[test]
    fn one_read_per_namespace_finds_each_workload_and_only_its_own_pods() {
        let workload = |namespace: &str, name: &str| {
            snapshot(&json!({"kind":"StatefulSet","metadata":{"name":name,"namespace":namespace,"uid":format!("{namespace}-{name}")},
                "spec":{"replicas":1,"selector":{"matchLabels":{"proofstorm.dev/component":name}}}}))
            .unwrap()
        };
        let pod = |name: &str, component: &str| json!({"kind":"Pod","metadata":{"name":name,"labels":{"proofstorm.dev/component":component}},"spec":{"nodeName":"agent-0"}});
        let chain = workload("cell-a", "chain");
        let mint = workload("cell-a", "mint");
        let other = workload("cell-b", "chain");
        let observed = Observed(BTreeMap::from([
            (
                "cell-a".to_owned(),
                vec![
                    json!({"kind":"StatefulSet","metadata":{"name":"chain","uid":"cell-a-chain"}}),
                    // A Deployment with the same name is a different workload.
                    json!({"kind":"Deployment","metadata":{"name":"mint","uid":"cell-a-mint"}}),
                    json!({"kind":"StatefulSet","metadata":{"name":"mint","uid":"cell-a-mint"}}),
                    pod("chain-0", "chain"),
                    pod("mint-0", "mint"),
                    pod("mint-1", "mint"),
                ],
            ),
            (
                "cell-b".to_owned(),
                vec![json!({"kind":"StatefulSet","metadata":{"name":"chain","uid":"replaced"}})],
            ),
        ]));
        assert_eq!(
            observed.object(&chain).unwrap()["metadata"]["uid"],
            "cell-a-chain"
        );
        assert_eq!(observed.pods(&chain).count(), 1);
        assert_eq!(observed.pods(&mint).count(), 2);
        // Another namespace's pods never count, and a replaced workload is refused.
        assert_eq!(observed.pods(&other).count(), 0);
        let replaced = observed.object(&other).unwrap_err();
        assert!(replaced.to_string().contains("was replaced"));
        assert!(
            replaced.downcast_ref::<ApiRequest>().is_none(),
            "a refusal is not retried"
        );
        // A missing workload is retried like a failed read.
        let missing = observed.object(&workload("cell-c", "chain")).unwrap_err();
        assert!(missing.downcast_ref::<ApiRequest>().is_some());
    }

    #[test]
    fn drain_uses_generation_annotation_and_both_action_phase_encodings() {
        let mut cell =
            json!({"metadata":{},"status":{"phase":"Ready","observedDesiredGeneration":1}});
        assert!(cell_settled(&cell));
        cell["metadata"]["annotations"] = json!({crate::updates::GENERATION:"2"});
        assert!(!cell_settled(&cell));
        cell["status"]["observedDesiredGeneration"] = json!(2);
        assert!(cell_settled(&cell));
        cell["metadata"]["deletionTimestamp"] = json!("now");
        assert!(!cell_settled(&cell));
        for phase in [
            "Succeeded",
            "succeeded",
            "Failed",
            "failed",
            "Cancelled",
            "cancelled",
        ] {
            assert!(idle(&json!({"status":{"phase":phase}})));
        }
        for phase in ["Pending", "Running", "building", "pushing"] {
            assert!(!idle(&json!({"status":{"phase":phase}})));
        }
        assert!(!idle(&json!({})));
    }

    #[test]
    fn retained_claims_establish_placement_before_stateless_services() {
        let mut value = json!({"kind":"StatefulSet","metadata":{"name":"btc","namespace":"cell","uid":"original"},
            "spec":{"replicas":1,"selector":{"matchLabels":{"component":"btc"}},
                "volumeClaimTemplates":[{"metadata":{"name":"data"}}]}});
        assert!(snapshot(&value).unwrap().persistent);
        value["spec"]
            .as_object_mut()
            .unwrap()
            .remove("volumeClaimTemplates");
        assert!(!snapshot(&value).unwrap().persistent);
        value["kind"] = json!("Deployment");
        value["spec"]["template"] =
            json!({"spec":{"volumes":[{"persistentVolumeClaim":{"claimName":"saved"}}]}});
        assert!(snapshot(&value).unwrap().persistent);
        value["spec"]["template"]["spec"]["volumes"] = json!([{"emptyDir":{}}]);
        assert!(!snapshot(&value).unwrap().persistent);
    }

    #[test]
    fn suspension_refuses_storage_deletion_and_preserves_stopped_components() {
        let mut value = json!({"kind":"StatefulSet","metadata":{"name":"btc","namespace":"cell","uid":"original","generation":2},
            "spec":{"replicas":0,"selector":{"matchLabels":{"component":"btc"}}}});
        let workload = snapshot(&value).unwrap();
        assert_eq!(workload.replicas, 0);
        assert!(ready(&workload, &value));
        value["spec"]["persistentVolumeClaimRetentionPolicy"] = json!({"whenScaled":"Delete"});
        assert!(snapshot(&value).is_err());
        value["spec"]["persistentVolumeClaimRetentionPolicy"] = json!({"whenScaled":"Retain"});
        value["spec"]["replicas"] = json!(1);
        let workload = snapshot(&value).unwrap();
        assert!(!ready(&workload, &value));
        value["status"] = json!({"observedGeneration":2,"readyReplicas":1});
        assert!(ready(&workload, &value));
    }
}
