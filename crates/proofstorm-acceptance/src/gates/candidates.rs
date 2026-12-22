//! Public managed-MCP source builds. Every successful image comes from a real Job.
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use crate::{GateContext, McpClient, cell, gate::CONTROL_NAMESPACE, json as expect};

pub(super) const CDK: &str = "d3dec24c784e8fec1fd65f853241c7a2261c7abd";
pub(super) const COCO: &str = "44e5101cbea370132af6e68f88e01b47e39431c4";
const NUTSHELL: &str = "18539020b4fa473ad8ad440e210720d2aaf8401a";
/// The commit of Bitcoin Core's `v32.1` tag, the profile's baseline.
const BITCOIN: &str = "f0de87f040621468b956f01f526a43a010310501";
/// The commit of LND's `v0.22.0-beta` tag, the profile's baseline.
const LND: &str = "116a9f6049b8d537ed6d0cfb04336501b7daf447";
/// Upstream's release build tags (`make/release_flags.mk`), which the
/// released image reports too.
const LND_RELEASE_TAGS: &[&str] = &[
    "autopilotrpc",
    "signrpc",
    "walletrpc",
    "chainrpc",
    "invoicesrpc",
    "watchtowerrpc",
    "neutrinorpc",
    "monitoring",
    "peersrpc",
    "kvdb_postgres",
    "kvdb_etcd",
    "kvdb_sqlite",
];
const COCO_PR: &str = "https://github.com/cashubtc/coco/pull/460";
/// Moves BIP34 from regtest's height 1 to 2: visible in `getdeploymentinfo`
/// and harmless to the mint and Lightning nodes on top.
const BITCOIN_ARG: &str = "-testactivationheight=bip34@2";

pub(super) fn pod_image(context: &GateContext, namespace: &str, image: &str) -> Result<()> {
    let pods = context
        .kubectl
        .get_json(&["get", "pods", "-n", namespace])?;
    ensure!(
        expect::array(&pods, "/items")?
            .iter()
            .any(|pod| pod["spec"]["containers"]
                .as_array()
                .is_some_and(|containers| containers
                    .iter()
                    .any(|container| container["image"] == image))),
        "ready cell did not deploy the exact selected image {image}"
    );
    context.record(&format!("{namespace}-selected-pods.json"), &pods)
}

fn startup_diagnostics(
    context: &GateContext,
    client: &mut McpClient,
    name: &str,
    prefix: &str,
) -> Result<()> {
    let status = cell::status(client, name)?;
    context.record(&format!("{prefix}-failed-status.json"), &status)?;
    let namespace = expect::string(&status, "/instance_namespace")?;
    let pods = context
        .kubectl
        .get_json(&["get", "pods", "-n", namespace])?;
    context.record(&format!("{prefix}-failed-pods.json"), &pods)?;
    // Readiness command failures live in events, not the daemon's stdout.
    let (ok, stdout, stderr) = context.kubectl.try_run(&[
        "get",
        "events",
        "-n",
        namespace,
        "--field-selector=type=Warning",
        "-o",
        "json",
    ])?;
    context.record(
        &format!("{prefix}-startup-warnings.json"),
        &json!({"available":ok,"stdout":stdout,"stderr":stderr}),
    )?;
    for pod in expect::array(&pods, "/items")?.iter().take(16) {
        let pod_name = expect::string(pod, "/metadata/name")?;
        let (ok, stdout, stderr) = context.kubectl.try_run(&[
            "logs",
            pod_name,
            "-n",
            namespace,
            "--all-containers=true",
            "--tail=100",
            "--prefix=true",
        ])?;
        context.record(
            &format!("{prefix}-{pod_name}-startup.json"),
            &json!({"available":ok,"stdout":stdout,"stderr":stderr}),
        )?;
    }
    Ok(())
}

/// Reassemble the public, digest-bound resource pages, including archived logs.
pub(super) fn resource(client: &mut McpClient, initial: &str) -> Result<Value> {
    let mut uri = initial.to_owned();
    let mut text = String::new();
    let mut digest = None;
    for _ in 0..256 {
        let response = client.request("resources/read", json!({"uri":uri}))?;
        let page: Value = serde_json::from_str(expect::string(&response, "/contents/0/text")?)?;
        let current = expect::string(&page, "/digest")?.to_owned();
        ensure!(
            digest.as_ref().is_none_or(|value| value == &current),
            "resource changed between pages"
        );
        digest = Some(current);
        ensure!(
            page["offset"].as_u64() == Some(text.chars().count() as u64),
            "resource page skipped content"
        );
        text.push_str(expect::string(&page, "/text")?);
        if let Some(next) = page["next_uri"].as_str() {
            next.clone_into(&mut uri);
        } else {
            return Ok(serde_json::from_str(&text)?);
        }
    }
    anyhow::bail!("resource exceeded the bounded acceptance read");
}

pub(super) fn wait(context: &GateContext, client: &mut McpClient, id: &str) -> Result<Value> {
    for _ in 0..32 {
        let receipt = client.call(
            "candidate_wait",
            json!({"candidate_id":id,"timeout_seconds":120}),
        )?;
        context.record(&format!("{id}-receipt.json"), &receipt)?;
        eprintln!("candidate {id}: {}", receipt["phase"]);
        if matches!(
            receipt["phase"].as_str(),
            Some("succeeded" | "failed" | "cancelled")
        ) {
            let record = resource(client, expect::string(&receipt, "/record_resource_uri")?)?;
            context.record(&format!("{id}-record.json"), &record)?;
            let logs = resource(client, expect::string(&receipt, "/logs_resource_uri")?)?;
            context.record(&format!("{id}-logs.json"), &logs)?;
            return Ok(receipt);
        }
    }
    anyhow::bail!("candidate {id} did not reach a terminal receipt");
}

fn source_cases(context: &GateContext, client: &mut McpClient) -> Result<()> {
    let id = "acceptance-coco-pr";
    let request = json!({"candidate_id":id,"implementation":"cocod-wallet","request_id":id,
        "source":{"type":"pull_request","url":COCO_PR}});
    let admitted = client.call("candidate_build", request.clone())?;
    context.record("candidate-real-pr-admission.json", &admitted)?;
    ensure!(
        admitted["source_resolved"] == true
            && admitted["commit_sha"] == "4936bdcafd88da3d6ad01b513b183833a853dc30",
        "public PR did not resolve to a commit: {admitted}"
    );
    let mut retry = request;
    retry["request_id"] = json!("acceptance-coco-pr-retry");
    let replay = client.call("candidate_build", retry)?;
    ensure!(
        replay["commit_sha"] == admitted["commit_sha"]
            && replay["catalog_entry"] == admitted["catalog_entry"],
        "retry changed the frozen PR identity"
    );
    client.call("candidate_cancel", json!({"candidate_id":id}))?;
    ensure!(
        wait(context, client, id)?["phase"] == "cancelled",
        "cancelled PR build did not terminate"
    );
    let missing = "acceptance-missing-commit";
    client.call(
        "candidate_build",
        json!({"candidate_id":missing,"implementation":"cocod-wallet","request_id":missing,
        "source":{"type":"commit","sha":"0000000000000000000000000000000000000001"}}),
    )?;
    let failed = wait(context, client, missing)?;
    ensure!(
        failed["phase"] == "failed" && failed["image"].is_null(),
        "missing source was not a build failure: {failed}"
    );
    ensure!(
        failed["failure"]["container"] == "source"
            && failed["failure"]["log_tail"].is_string()
            && expect::string(&failed, "/message")?.starts_with("The source step failed"),
        "failure is not a plain message with typed details: {failed}"
    );
    let catalog = client.call(
        "catalog_list",
        json!({"origins":["candidate"],"query":"acceptance-"}),
    )?;
    ensure!(
        expect::array(&catalog, "/items")?.is_empty(),
        "failed/cancelled attempts entered the image catalog"
    );
    Ok(())
}

fn active_build_drain(context: &GateContext, client: &mut McpClient) -> Result<()> {
    let stopped = crate::process::capture(context.command(&["stop", "--timeout", "1"])?, 60)?;
    let result = (|| -> Result<()> {
        ensure!(
            !stopped.status.success(),
            "stop ignored the active candidate build"
        );
        let refusal = client.call_error(
            "candidate_build",
            json!({"candidate_id":"acceptance-during-drain","implementation":"cocod-wallet",
            "request_id":"acceptance-during-drain","source":{"type":"commit","sha":COCO}}),
        )?;
        ensure!(
            refusal["data"]["code"] == "runtime_suspended",
            "build was not refused during drain: {refusal}"
        );
        let listed = client.call("candidate_list", json!({"id":"acceptance-during-drain"}))?;
        ensure!(
            expect::array(&listed, "/items")?.is_empty(),
            "draining installation admitted a build record"
        );
        context.record(
            "candidate-active-drain.json",
            &json!({"stop_incomplete":true,"new_build_refused":true,"refusal":refusal}),
        )
    })();
    let resumed = context.cli(&["start"])?;
    ensure!(
        resumed["ready"] == true,
        "could not resume after incomplete stop"
    );
    result
}

fn suspension(
    context: &GateContext,
    client: &mut McpClient,
    name: &str,
    receipt: &Value,
) -> Result<()> {
    let uri = expect::string(receipt, "/record_resource_uri")?;
    let record = resource(client, uri)?;
    let before = cell::status(client, name)?;
    for cycle in 0..2 {
        eprintln!("candidate installation stop/start cycle {}", cycle + 1);
        ensure!(
            context.cli(&["stop"])?["state"] == "stopped",
            "candidate installation did not stop"
        );
        ensure!(
            resource(client, uri)? == record,
            "stopped recorded build changed"
        );
        let catalog = client.call(
            "catalog_list",
            json!({"origins":["candidate"],"implementations":["cocod-wallet"]}),
        )?;
        ensure!(
            expect::array(&catalog, "/items")?
                .iter()
                .any(|entry| entry["version"] == receipt["catalog_entry"]["version"]),
            "stopped catalog lost the candidate"
        );
        ensure!(
            context.cli(&["start"])?["ready"] == true,
            "candidate installation did not restart"
        );
        let after = cell::wait_ready(client, name)?;
        ensure!(
            before["instance_key"] == after["instance_key"] && resource(client, uri)? == record,
            "restart changed cell/build identity"
        );
        pod_image(
            context,
            expect::string(&after, "/instance_namespace")?,
            expect::string(receipt, "/image")?,
        )?;
        context.record(
            &format!("candidate-suspension-{cycle}.json"),
            &json!({"passed":true,"image":receipt["image"],"instance_key":after["instance_key"]}),
        )?;
    }
    Ok(())
}

pub(super) fn retained_logs(
    context: &GateContext,
    client: &mut McpClient,
    receipt: &Value,
) -> Result<()> {
    let id = expect::string(receipt, "/candidate_id")?;
    let uri = expect::string(receipt, "/logs_resource_uri")?;
    let before = resource(client, uri)?;
    ensure!(
        expect::string(&before, "/logs/buildkit/text")?.contains("exporting manifest sha256:"),
        "retained successful build log omitted terminal image export"
    );
    let builds =
        context
            .kubectl
            .get_json(&["get", "proofstormcandidatebuilds", "-n", CONTROL_NAMESPACE])?;
    let build = expect::array(&builds, "/items")?
        .iter()
        .find(|build| build["spec"]["candidateId"] == id)
        .context("candidate runtime record missing")?;
    let job = expect::string(build, "/status/jobName")?;
    context.kubectl.run(&[
        "delete",
        "job",
        job,
        "-n",
        CONTROL_NAMESPACE,
        "--ignore-not-found",
        "--wait=true",
        "--timeout=60s",
    ])?;
    ensure!(
        resource(client, uri)? == before,
        "archived logs changed after Job cleanup"
    );
    ensure!(
        client.call(
            "candidate_wait",
            json!({"candidate_id":id,"timeout_seconds":1})
        )?["image"]
            == receipt["image"],
        "Job cleanup changed the terminal image"
    );
    context.record(
        &format!("{id}-job-cleanup.json"),
        &json!({"job":job,"archived_logs_retained":true}),
    )
}

fn wallet_cell(context: &GateContext, client: &mut McpClient, receipt: &Value) -> Result<()> {
    let implementation = expect::string(receipt, "/catalog_entry/implementation")?;
    let coco = implementation == "cocod-wallet";
    let (name, mut document) = if coco {
        ("cocod-wallet-instance", super::cocod_wallet::document())
    } else {
        ("cdk-wallet-instance", super::cdk_wallet::document(0))
    };
    let (component, component_id) = match implementation {
        "bitcoin-core" => (0, "chain"),
        // The payer stays a released LND, so payments cross candidate and release.
        "lnd" => (1, "mint-lnd"),
        "cdk" | "nutshell" => (3, "mint"),
        _ => (4, "wallet-a"),
    };
    document["components"][component]["version"] = receipt["catalog_entry"]["version"].clone();
    if implementation == "nutshell" {
        document["components"][component]["implementation"] = json!(implementation);
        document["components"][component]["config_version"] = json!("nutshell-mint/0.20/v1");
    } else if implementation == "nutshell-wallet" {
        document["components"][component]["implementation"] = json!(implementation);
        document["components"][component]["config_version"] = json!("nutshell-wallet/0.20/v1");
    } else if implementation == "bitcoin-core" {
        document["components"][component]["config"]["native_args"] = json!([BITCOIN_ARG]);
        let allow = document["policy"]["allow"]
            .as_array_mut()
            .context("cell policy has no allow list")?;
        allow.push(json!("bitcoin.native_config_override"));
    }
    let prefix = format!("candidate-{implementation}");
    let preview = client.call(
        "cell_plan",
        json!({"name":name,"cell":document,"request_id":"candidate-cell-plan"}),
    )?;
    let reviewed = cell::review(client, &preview)?;
    context.record(&format!("{prefix}-plan.json"), &reviewed)?;
    let lock = expect::array(&reviewed, "/lock/entries")?
        .iter()
        .find(|entry| entry["component_id"] == component_id)
        .context("candidate wallet lock missing")?;
    ensure!(
        lock["image"] == receipt["image"] && lock["source"]["commit_sha"] == receipt["commit_sha"],
        "saved plan lost candidate image/source: {lock}"
    );
    if implementation == "bitcoin-core" {
        ensure!(
            lock["unverified_native_overrides"] == json!(["-testactivationheight"]),
            "lock does not list the extra argument as unverified: {lock}"
        );
    }
    let accepted = cell::apply(client, &preview)?;
    let result = (|| -> Result<()> {
        let ready = cell::wait_ready(client, name)?;
        context.record(&format!("{prefix}-ready.json"), &ready)?;
        let namespace = expect::string(&ready, "/instance_namespace")?;
        let pods = context
            .kubectl
            .get_json(&["get", "pods", "-n", namespace])?;
        ensure!(
            expect::array(&pods, "/items")?
                .iter()
                .any(|pod| pod["spec"]["containers"]
                    .as_array()
                    .is_some_and(|containers| containers
                        .iter()
                        .any(|container| container["image"] == receipt["image"]))),
            "ready cell did not deploy the exact candidate image"
        );
        context.record(&format!("{prefix}-pods.json"), &pods)?;
        if implementation == "bitcoin-core" {
            bitcoin_version(context, namespace, receipt)?;
        } else if implementation == "lnd" {
            lnd_version(context, namespace, receipt)?;
        }
        let directory = context.work().join(format!("{prefix}-payment"));
        std::fs::create_dir(&directory)?;
        if coco {
            super::cocod_wallet::exercise(context, client, &directory, namespace)?;
            suspension(context, client, name, receipt)?;
        } else if implementation == "nutshell-wallet" {
            super::candidates_nutshell::exercise(context, client)?;
        } else {
            super::cdk_wallet::exercise(context, client, &directory, namespace, 0)?;
        }
        let evidence = cell::export(context, client, name)?;
        context.record(&format!("{prefix}-evidence.json"), &evidence)?;
        let exported = expect::array(&evidence, "/content/revisions")?
            .iter()
            .filter_map(|revision| revision.pointer("/lock/entries")?.as_array())
            .flatten()
            .find(|entry| entry["component_id"] == component_id)
            .context("exported candidate lock missing")?;
        ensure!(
            exported["image"] == receipt["image"]
                && exported["source"]["commit_sha"] == receipt["commit_sha"]
                && exported["source"]["provenance"] == lock["source"]["provenance"],
            "exported experiment lost frozen candidate evidence"
        );
        Ok(())
    })();
    if result.is_err() {
        let diagnostics = startup_diagnostics(context, client, name, &prefix);
        if let Err(error) = diagnostics {
            context.record(
                &format!("{prefix}-diagnostics-error.json"),
                &json!({"error":format!("{error:#}")}),
            )?;
        }
    }
    context.record(&format!("{prefix}-cell-outcome.json"), &json!({"passed":result.is_ok(),"error":result.as_ref().err().map(|error|format!("{error:#}"))}))?;
    let removed = client.call(
        "cell_remove",
        json!({"name":name,"expected_instance_key":accepted["instance_key"],"timeout_seconds":120}),
    );
    if removed.is_ok() {
        context.record(
            &format!("{prefix}-closed.json"),
            &cell::wait_closed(client, name)?,
        )?;
    }
    result?;
    removed?;
    Ok(())
}

/// The chain runs the candidate's binary: release-branch sources report only
/// the base release's version, so the image records its commit beside it.
/// The extra argument from `native_args` reached the daemon.
fn bitcoin_version(context: &GateContext, namespace: &str, receipt: &Value) -> Result<()> {
    let exec = |command: &[&str]| {
        let mut args = vec!["exec", "-n", namespace, "chain-0", "-c", "component", "--"];
        args.extend_from_slice(command);
        context.kubectl.try_run(&args)
    };
    let version = exec(&["bitcoind", "-version"])?;
    let revision = exec(&["cat", "/usr/local/share/bitcoin-core-revision"])?;
    let deployments = exec(&[
        "bitcoin-cli",
        "-regtest",
        "-rpcuser=proofstorm",
        "-rpcpassword=proofstorm-regtest-only",
        "getdeploymentinfo",
    ])?;
    context.record(
        "candidate-bitcoin-core-version.json",
        &json!({"version":version, "revision":revision, "deployments":deployments}),
    )?;
    ensure!(deployments.0, "getdeploymentinfo failed: {}", deployments.1);
    let bip34 = serde_json::from_str::<Value>(&deployments.1)?["deployments"]["bip34"].clone();
    ensure!(
        bip34["height"] == 2,
        "{BITCOIN_ARG} did not reach the daemon: bip34 is {bip34}"
    );
    let commit = expect::string(receipt, "/commit_sha")?;
    let release = format!("v{}", proofstorm_core::BITCOIN_VERSION);
    ensure!(
        version.0
            && version
                .1
                .lines()
                .next()
                .is_some_and(|line| line.contains(&release)),
        "candidate bitcoind does not report {release}: {}",
        version.1
    );
    ensure!(
        revision.0 && revision.1.trim() == commit,
        "candidate image does not record commit {commit}: {}",
        revision.1
    );
    Ok(())
}

/// The mint's LND runs the candidate's binary: its version names the base
/// release and the frozen commit, built with upstream's release tags.
fn lnd_version(context: &GateContext, namespace: &str, receipt: &Value) -> Result<()> {
    let version = context.kubectl.try_run(&[
        "exec",
        "-n",
        namespace,
        "mint-lnd-0",
        "-c",
        "component",
        "--",
        "lncli",
        "--lnddir=/home/lnd/.lnd",
        "--network=regtest",
        "version",
    ])?;
    context.record("candidate-lnd-version.json", &json!({"version":version}))?;
    ensure!(version.0, "lncli version failed: {}", version.1);
    let lnd = serde_json::from_str::<Value>(&version.1)?["lnd"].clone();
    let commit = expect::string(receipt, "/commit_sha")?;
    ensure!(
        lnd["commit"] == commit
            && lnd["version"]
                .as_str()
                .is_some_and(|version| version.starts_with(proofstorm_core::LND_VERSION)),
        "candidate lnd does not report {} at {commit}: {lnd}",
        proofstorm_core::LND_VERSION
    );
    let tags = expect::array(&lnd, "/build_tags")?;
    let missing = LND_RELEASE_TAGS
        .iter()
        .filter(|tag| !tags.iter().any(|built| built == **tag))
        .collect::<Vec<_>>();
    ensure!(
        missing.is_empty(),
        "candidate lnd lacks release build tags {missing:?}: {lnd}"
    );
    Ok(())
}

/// A build that is still running answers log reads with its newest lines, and
/// says so plainly before it has written any.
fn live_logs(context: &GateContext, client: &mut McpClient, id: &str) -> Result<()> {
    let uri = format!("proofstorm://candidate-build/{id}/logs");
    for _ in 0..150 {
        let response = client.response("resources/read", json!({"uri":uri}))?;
        if let Some(error) = response.get("error") {
            ensure!(
                error["data"]["code"] == "candidate_logs_pending",
                "running build refused a log read: {error}"
            );
        } else {
            let page: Value =
                serde_json::from_str(expect::string(&response, "/result/contents/0/text")?)?;
            ensure!(
                page["live"] == true && !expect::string(&page, "/text")?.is_empty(),
                "running build returned no live log: {page}"
            );
            let receipt = client.call(
                "candidate_wait",
                json!({"candidate_id":id,"timeout_seconds":1}),
            )?;
            ensure!(
                receipt["started_at_unix"].is_i64() && receipt["elapsed_seconds"].is_u64(),
                "running build reports no progress: {receipt}"
            );
            return context.record(
                &format!("{id}-live-logs.json"),
                &json!({"page":page,"receipt":receipt}),
            );
        }
        std::thread::sleep(std::time::Duration::from_secs(2));
    }
    anyhow::bail!("candidate {id} never showed a live log");
}

fn build(context: &GateContext, client: &mut McpClient, implementation: &str) -> Result<Value> {
    if implementation == "cocod-wallet" {
        source_cases(context, client)?;
    }
    let sha = match implementation {
        "cocod-wallet" => COCO,
        "nutshell" | "nutshell-wallet" => NUTSHELL,
        "bitcoin-core" => BITCOIN,
        "lnd" => LND,
        _ => CDK,
    };
    let id = format!("acceptance-{implementation}");
    let source = match implementation {
        "nutshell-wallet" => json!({"type":"tag","tag":"0.21.0"}),
        "bitcoin-core" => {
            json!({"type":"tag","tag":format!("v{}", proofstorm_core::BITCOIN_VERSION)})
        }
        "lnd" => json!({"type":"tag","tag":format!("v{}", proofstorm_core::LND_VERSION)}),
        _ => json!({"type":"commit","sha":sha}),
    };
    let request =
        json!({"candidate_id":id,"implementation":implementation,"request_id":id,"source":source});
    context.record(&format!("{id}-request.json"), &request)?;
    client.call("candidate_build", request)?;
    if implementation == "cocod-wallet" {
        active_build_drain(context, client)?;
    }
    live_logs(context, client, &id)?;
    let receipt = wait(context, client, &id)?;
    ensure!(
        receipt["phase"] == "succeeded",
        "candidate build failed: {receipt}"
    );
    ensure!(
        receipt["commit_sha"] == sha && expect::string(&receipt, "/image")?.contains("@sha256:"),
        "build did not retain frozen source and immutable image"
    );
    let catalog = client.call(
        "catalog_list",
        json!({"implementations":[implementation],"origins":["candidate"]}),
    )?;
    ensure!(
        expect::array(&catalog, "/items")?
            .iter()
            .any(
                |entry| entry["version"] == receipt["catalog_entry"]["version"]
                    && entry["origin"] == "candidate"
            ),
        "successful build is absent from the filtered catalog: {catalog}"
    );
    context.record(&format!("{id}-catalog.json"), &catalog)?;
    let entry = client.call(
        "catalog_entry_read",
        json!({"id":implementation,"version":receipt["catalog_entry"]["version"]}),
    )?;
    context.record(&format!("{id}-entry.json"), &entry)?;
    retained_logs(context, client, &receipt)?;
    Ok(receipt)
}

pub fn run(context: &GateContext, implementation: &str) -> Result<()> {
    let mut client = context.managed_session(&format!("candidate-{implementation}"))?;
    let receipt = build(context, &mut client, implementation)?;
    let payment = matches!(
        implementation,
        "cocod-wallet"
            | "cdk-cli-wallet"
            | "nutshell-wallet"
            | "cdk"
            | "nutshell"
            | "bitcoin-core"
            | "lnd"
    );
    if payment {
        wallet_cell(context, &mut client, &receipt)?;
    }
    context.record(
        &format!("acceptance-{implementation}-outcome.json"),
        &json!({"build_catalog_retention_passed":true,
        "payment_exercised":payment,"image":receipt["image"],"commit_sha":receipt["commit_sha"]}),
    )
}

/// One real source build, exercised through linked Lightning, embedded LDK
/// and embedded BDK configurations of the one CDK entry.
pub fn run_cdk_modes(context: &GateContext) -> Result<()> {
    let mut client = context.managed_session("candidate-cdk-modes")?;
    let receipt = build(context, &mut client, "cdk")?;
    ensure!(
        expect::array(&receipt, "/catalog_entries")?.len() == 1,
        "the CDK build must publish exactly one catalog entry"
    );
    let entry = client.call(
        "catalog_entry_read",
        json!({"id":"cdk","version":receipt["catalog_entry"]["version"]}),
    )?;
    context.record("candidate-cdk-shared-cdk.json", &entry)?;
    let builds = client.call("candidate_list", json!({"id":"acceptance-cdk"}))?;
    ensure!(
        expect::array(&builds, "/items")?.len() == 1,
        "expected one CDK build record"
    );
    context.record("candidate-cdk-shared-build.json", &builds)?;
    let record = resource(
        &mut client,
        expect::string(&receipt, "/record_resource_uri")?,
    )?;
    let source_version = super::candidate_source::cdk_version(&record, &receipt)?;
    context.record("candidate-cdk-source-version.json", &json!({"repository":record["repository"], "commit_sha":record["commit_sha"], "version":source_version}))?;
    wallet_cell(context, &mut client, &receipt)?;
    super::cdk_ldk::run_candidate(context, client, &receipt, &source_version)?;
    let client = context.managed_session("candidate-cdk-modes")?;
    super::cdk_bdk_stress::run_candidate(context, client, &receipt, &source_version)?;
    context.record("candidate-cdk-modes-outcome.json", &json!({"passed":true,"build_count":1,"image":receipt["image"],"modes":["linked-lightning","embedded-ldk","embedded-bdk"]}))
}
