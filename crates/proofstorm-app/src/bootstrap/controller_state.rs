//! Where the controller has got to, for waits that follow progress (PS-69):
//! how far its pod is, why it is stuck, and whether waiting can't help.
use super::kube;
use crate::installation::Installation;
use anyhow::Result;
use serde_json::Value;

/// One look at the controller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ControllerState {
    /// The current rollout's only pod serves with the expected image.
    pub ready: bool,
    /// Milestones its furthest pod has reached: created, scheduled, each volume
    /// bound, containers started, ready. Compared only against itself.
    pub position: u32,
    /// Where it is, in plain words.
    pub detail: String,
    /// A failure that waiting can't fix, with its reason.
    pub definite: Option<String>,
}

/// Read the controller's deployment, pods and claims in one call. An error means
/// the API couldn't be read; the caller treats that as no progress.
pub(crate) fn controller_state(
    installation: &Installation,
    expected: &Value,
) -> Result<ControllerState> {
    let list: Value = serde_json::from_str(&kube(
        installation,
        &[
            "get",
            "deployments,pods,persistentvolumeclaims",
            "-n",
            "proofstorm-system",
            "-o",
            "json",
        ],
    )?)?;
    Ok(assess(
        list["items"].as_array().map_or(&[][..], Vec::as_slice),
        expected["image"].as_str().unwrap_or_default(),
    ))
}

/// Container waiting reasons that retrying won't fix.
const DEFINITE: &[&str] = &[
    "InvalidImageName",
    "ErrImageNeverPull",
    "CreateContainerConfigError",
];

fn assess(items: &[Value], image: &str) -> ControllerState {
    let state = |position, detail: String, definite| ControllerState {
        ready: false,
        position,
        detail,
        definite,
    };
    let Some(deployment) = items
        .iter()
        .find(|item| item["kind"] == "Deployment" && item["metadata"]["name"] == "proofstormd")
    else {
        return state(
            0,
            "the controller deployment doesn't exist yet".into(),
            None,
        );
    };
    if deployment["spec"]["template"]["spec"]["containers"][0]["image"] != image {
        return state(
            0,
            String::new(),
            Some("controller image differs from this installed bundle".into()),
        );
    }
    let status = &deployment["status"];
    // Recreate strategy, one replica: no old pod may still be counted.
    let ready = status["observedGeneration"] == deployment["metadata"]["generation"]
        && [
            "replicas",
            "updatedReplicas",
            "readyReplicas",
            "availableReplicas",
        ]
        .iter()
        .all(|field| status[*field] == 1);
    let selector = deployment["spec"]["selector"]["matchLabels"].as_object();
    let best = items
        .iter()
        .filter(|item| {
            item["kind"] == "Pod"
                && item["metadata"]["deletionTimestamp"].is_null()
                && item["spec"]["containers"][0]["image"] == image
                && selector.is_some_and(|selector| {
                    selector
                        .iter()
                        .all(|(key, value)| item["metadata"]["labels"][key] == *value)
                })
        })
        .map(|pod| pod_progress(pod, items))
        .max_by_key(|progress| progress.position);
    if let Some(progress) = best {
        return ControllerState { ready, ..progress };
    }
    // A quota or admission refusal shows up on the deployment, not a pod.
    let refused = status["conditions"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|condition| condition["type"] == "ReplicaFailure" && condition["status"] == "True")
        .and_then(|condition| condition["message"].as_str());
    state(
        0,
        refused.map_or_else(
            || "waiting for the controller pod to be created".into(),
            |message| format!("the controller pod can't be created: {message}"),
        ),
        None,
    )
}

fn pod_progress(pod: &Value, items: &[Value]) -> ControllerState {
    let name = pod["metadata"]["name"].as_str().unwrap_or("controller pod");
    let mut position = 1;
    let state = |position, detail: String, definite| ControllerState {
        ready: false,
        position,
        detail,
        definite,
    };
    if pod["spec"]["nodeName"].as_str().is_none_or(str::is_empty) {
        let unscheduled = condition(pod, "PodScheduled")
            .filter(|condition| condition["status"] == "False")
            .and_then(|condition| condition["message"].as_str());
        return state(
            position,
            unscheduled.map_or_else(
                || format!("{name} is waiting to be scheduled"),
                |message| format!("{name} can't be scheduled yet: {message}"),
            ),
            None,
        );
    }
    position += 1;
    for claim in pod["spec"]["volumes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|volume| volume["persistentVolumeClaim"]["claimName"].as_str())
    {
        let phase = items
            .iter()
            .find(|item| {
                item["kind"] == "PersistentVolumeClaim" && item["metadata"]["name"] == claim
            })
            .and_then(|item| item["status"]["phase"].as_str());
        if phase != Some("Bound") {
            return state(
                position,
                format!("volume {claim} is {}", phase.unwrap_or("missing")),
                None,
            );
        }
        position += 1;
    }
    for container in pod["status"]["containerStatuses"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let waiting = &container["state"]["waiting"];
        if waiting.is_object() {
            let reason = waiting["reason"].as_str().unwrap_or("Waiting");
            let message = waiting["message"].as_str().unwrap_or_default();
            let mut detail = format!("{name} is waiting: {reason}");
            if !message.is_empty() {
                detail = format!("{detail}: {message}");
            }
            let restarts = container["restartCount"].as_u64().unwrap_or(0);
            if restarts > 0 {
                let last = container["lastState"]["terminated"]["reason"]
                    .as_str()
                    .unwrap_or("exited");
                detail = format!("{detail} (restarted {restarts} times; last: {last})");
            }
            // A missing image is final; an unreachable registry may come back.
            let missing = matches!(reason, "ErrImagePull" | "ImagePullBackOff")
                && (message.contains("not found") || message.contains("manifest unknown"));
            let definite = (DEFINITE.contains(&reason) || missing).then(|| detail.clone());
            return state(position, detail, definite);
        }
    }
    let started = pod["status"]["containerStatuses"]
        .as_array()
        .is_some_and(|statuses| {
            !statuses.is_empty()
                && statuses
                    .iter()
                    .all(|status| status["state"]["running"].is_object())
        });
    if !started {
        return state(position, format!("{name} is starting its container"), None);
    }
    position += 1;
    if condition(pod, "Ready").is_some_and(|condition| condition["status"] == "True") {
        return state(position + 1, format!("{name} is ready"), None);
    }
    state(
        position,
        format!("{name} is running but not ready yet"),
        None,
    )
}

fn condition<'a>(pod: &'a Value, kind: &str) -> Option<&'a Value> {
    pod["status"]["conditions"]
        .as_array()?
        .iter()
        .find(|condition| condition["type"] == kind)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const IMAGE: &str = "registry/proofstormd@sha256:abc";

    fn deployment(status: Value) -> Value {
        let mut deployment = json!({"kind":"Deployment","metadata":{"name":"proofstormd","generation":2},
            "spec":{"selector":{"matchLabels":{"app":"proofstormd"}},
                "template":{"spec":{"containers":[{"image":IMAGE}]}}}});
        deployment["status"] = status;
        deployment
    }

    fn pod(node: Option<&str>, statuses: Value, conditions: Value) -> Value {
        let mut pod = json!({"kind":"Pod","metadata":{"name":"proofstormd-1","labels":{"app":"proofstormd"}},
            "spec":{"nodeName":node,"containers":[{"image":IMAGE}],
                "volumes":[{"persistentVolumeClaim":{"claimName":"proofstormd-private"}}]}});
        pod["status"] = json!({});
        pod["status"]["containerStatuses"] = statuses;
        pod["status"]["conditions"] = conditions;
        pod
    }

    fn claim(phase: &str) -> Value {
        json!({"kind":"PersistentVolumeClaim","metadata":{"name":"proofstormd-private"},"status":{"phase":phase}})
    }

    #[test]
    fn each_milestone_moves_the_controller_forward_and_names_where_it_is() {
        let unready = deployment(json!({"observedGeneration":2,"replicas":1,"updatedReplicas":1}));
        let steps = [
            vec![unready.clone()],
            vec![
                unready.clone(),
                claim("Pending"),
                pod(
                    None,
                    json!([]),
                    json!([{"type":"PodScheduled","status":"False","message":"0/2 nodes are available"}]),
                ),
            ],
            vec![
                unready.clone(),
                claim("Pending"),
                pod(Some("agent-0"), json!([]), json!([])),
            ],
            vec![
                unready.clone(),
                claim("Bound"),
                pod(
                    Some("agent-0"),
                    json!([{"state":{"waiting":{"reason":"ContainerCreating"}}}]),
                    json!([]),
                ),
            ],
            vec![
                unready.clone(),
                claim("Bound"),
                pod(
                    Some("agent-0"),
                    json!([{"state":{"running":{}}}]),
                    json!([]),
                ),
            ],
        ];
        let states = steps
            .iter()
            .map(|items| assess(items, IMAGE))
            .collect::<Vec<_>>();
        assert!(
            states
                .windows(2)
                .all(|pair| pair[1].position > pair[0].position),
            "{states:?}"
        );
        assert!(states[1].detail.contains("0/2 nodes are available"));
        assert!(
            states[2]
                .detail
                .contains("volume proofstormd-private is Pending")
        );
        assert!(
            states
                .iter()
                .all(|state| !state.ready && state.definite.is_none())
        );
        // Ready only once the deployment's one current pod serves.
        let serving = deployment(
            json!({"observedGeneration":2,"replicas":1,"updatedReplicas":1,"readyReplicas":1,"availableReplicas":1}),
        );
        let ready = assess(
            &[
                serving,
                claim("Bound"),
                pod(
                    Some("agent-0"),
                    json!([{"state":{"running":{}}}]),
                    json!([{"type":"Ready","status":"True"}]),
                ),
            ],
            IMAGE,
        );
        assert!(ready.ready && ready.position > states[4].position);
    }

    #[test]
    fn only_unfixable_failures_are_definite() {
        let unready = deployment(json!({"observedGeneration":2}));
        let waiting = |reason: &str, message: &str| {
            assess(
                &[
                    unready.clone(),
                    claim("Bound"),
                    pod(
                        Some("agent-0"),
                        json!([{"state":{"waiting":{"reason":reason,"message":message}},"restartCount":3,"lastState":{"terminated":{"reason":"Error"}}}]),
                        json!([]),
                    ),
                ],
                IMAGE,
            )
        };
        assert!(
            waiting("ImagePullBackOff", "manifest unknown")
                .definite
                .is_some()
        );
        assert!(
            waiting("CreateContainerConfigError", "secret missing")
                .definite
                .is_some()
        );
        // A registry still starting, or a crash loop, may recover: report, keep waiting.
        assert!(
            waiting("ImagePullBackOff", "connection refused")
                .definite
                .is_none()
        );
        let crashing = waiting("CrashLoopBackOff", "back-off 40s");
        assert!(crashing.definite.is_none());
        assert!(crashing.detail.contains("restarted 3 times; last: Error"));
        // Another image is never waited for.
        let foreign = assess(&[deployment(json!({}))], "registry/other@sha256:def");
        assert!(foreign.definite.unwrap().contains("differs"));
    }
}
