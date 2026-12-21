use crate::{Error, Runtime};
use k8s_openapi::api::core::v1::Pod;
use kube::{
    Api, ResourceExt,
    api::{ListParams, LogParams},
};
use proofstorm_core::CandidateBuild;
use proofstorm_kube::CANDIDATE_BUILD_LABEL;
use proofstorm_store::Store;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct CandidateReadQuery {
    pub id: String,
    pub path: String,
    pub offset: usize,
    pub limit: usize,
    pub expected_digest: Option<String>,
}
impl Default for CandidateReadQuery {
    fn default() -> Self {
        Self {
            id: String::new(),
            path: String::new(),
            offset: 0,
            limit: 4096,
            expected_digest: None,
        }
    }
}

const LOGS_PATH: &str = "/diagnostics";
const PAGE_CHARS: usize = 2048;

/// [`read`], except that the logs of an unfinished build are its newest lines,
/// read from the running build as one page.
pub async fn read_or_tail(
    runtime: Option<&Runtime>,
    store: &Store,
    workspace: &str,
    principal: &str,
    query: &CandidateReadQuery,
) -> Result<Value, Error> {
    if query.path == LOGS_PATH {
        let candidate = store.candidate_build(workspace, principal, &query.id)?;
        if !candidate.phase.terminal() {
            let runtime = runtime.ok_or_else(|| {
                Error::problem(
                    "runtime_unavailable",
                    "The build has not finished, and its live log needs the runtime",
                )
            })?;
            // The saved phase can lag behind a build that just finished.
            let candidate = super::observe(runtime, store, workspace, candidate).await?;
            if !candidate.phase.terminal() {
                return tail(runtime, &candidate).await;
            }
        }
    }
    read(store, workspace, principal, query)
}

async fn tail(runtime: &Runtime, candidate: &CandidateBuild) -> Result<Value, Error> {
    let pods = Api::<Pod>::namespaced(runtime.client.clone(), &runtime.control_namespace);
    let selector = format!("{CANDIDATE_BUILD_LABEL}={}", candidate.resource_name);
    let observed = pods.list(&ListParams::default().labels(&selector)).await?;
    if let Some(pod) = observed.items.first() {
        for container in ["buildkit", "source"] {
            let params = LogParams {
                container: Some(container.into()),
                tail_lines: Some(40),
                ..Default::default()
            };
            // A container that has not started yet answers with an error.
            let log = pods
                .logs(&pod.name_any(), &params)
                .await
                .unwrap_or_default();
            if !log.is_empty() {
                let text = newest(&log, PAGE_CHARS);
                return Ok(
                    json!({"id":candidate.id,"path":LOGS_PATH,"live":true,"container":container,
                    "digest":proofstorm_core::digest_json(&text),"text":text,"offset":0,"next_offset":null}),
                );
            }
        }
    }
    Err(Error::problem(
        "candidate_logs_pending",
        "The build has not written a log yet; read again shortly",
    ))
}

fn newest(log: &str, maximum_chars: usize) -> &str {
    let skipped = log.chars().count().saturating_sub(maximum_chars);
    log.char_indices()
        .nth(skipped)
        .map_or("", |(start, _)| &log[start..])
}

pub fn read(
    store: &Store,
    workspace: &str,
    principal: &str,
    query: &CandidateReadQuery,
) -> Result<Value, Error> {
    if query.path.len() > 512 || !(1..=4096).contains(&query.limit) {
        return Err(Error::problem(
            "candidate_read_invalid",
            "Use a bounded path and limit 1..4096",
        ));
    }
    let candidate = store.candidate_build(workspace, principal, &query.id)?;
    let record =
        serde_json::to_value(&candidate).map_err(|e| Error::failure(e.to_string(), None))?;
    let value = record.pointer(&query.path).ok_or_else(|| {
        Error::problem(
            "candidate_path_missing",
            "The build record has nothing at this path; a build that never started has no logs",
        )
    })?;
    let text = value
        .as_str()
        .map_or_else(|| serde_json::to_string_pretty(value), |s| Ok(s.to_owned()))
        .map_err(|e| Error::failure(e.to_string(), None))?;
    let digest =
        proofstorm_core::digest_json(&(workspace, principal, &query.id, &query.path, &text));
    if query
        .expected_digest
        .as_ref()
        .is_some_and(|expected| expected != &digest)
    {
        return Err(Error::problem(
            "candidate_read_changed",
            "Record changed; restart from offset zero",
        ));
    }
    let count = text.chars().count();
    if query.offset > count {
        return Err(Error::problem(
            "candidate_read_invalid",
            "Offset exceeds the selected value",
        ));
    }
    let selected = text
        .chars()
        .skip(query.offset)
        .take(query.limit.min(PAGE_CHARS))
        .collect::<String>();
    let next = query.offset + selected.chars().count();
    Ok(
        json!({"id":query.id,"path":query.path,"digest":digest,"text":selected,"offset":query.offset,"next_offset":(next < count).then_some(next)}),
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_live_tail_keeps_the_newest_characters() {
        assert_eq!(super::newest("🦀 94%\n🦀 95%", 5), "🦀 95%");
        assert_eq!(super::newest("short", 10), "short");
        assert_eq!(super::newest("", 10), "");
    }
}
