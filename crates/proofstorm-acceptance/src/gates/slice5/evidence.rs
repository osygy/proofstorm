//! Assert the scenario's named operations, not one monolithic action count.
use super::{
    Scenario,
    common::{EXPERIMENT, INSTANCE, action_kinds, kinds_by_operation},
    compose::Materialized,
};
use crate::{GateContext, McpClient, json as expect};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

fn expected(scenario: Scenario) -> BTreeMap<&'static str, &'static str> {
    let operations: &[(&str, &str)] = match scenario {
        Scenario::Recovery => &[
            ("lost-probe", "reachability_oracle"),
            ("cancelled-probe", "reachability_oracle"),
            ("payer-stop", "component_stop"),
            ("payer-start", "component_start"),
            ("payer-restart", "component_restart"),
        ],
        Scenario::Network => &[
            ("reachability-baseline", "reachability_oracle"),
            ("wallet-mint-partition", "network_partition"),
            ("reachability-wallet-blocked", "reachability_oracle"),
            ("reachability-receiver-open", "reachability_oracle"),
            ("receiver-wallet-mint-partition", "network_partition"),
            ("reachability-receiver-blocked", "reachability_oracle"),
            ("reachability-wallet-reconstructed", "reachability_oracle"),
            ("reachability-receiver-reconstructed", "reachability_oracle"),
            ("wallet-mint-heal", "network_heal"),
            ("reachability-wallet-healed", "reachability_oracle"),
            ("reachability-receiver-still-blocked", "reachability_oracle"),
            ("receiver-wallet-mint-heal", "network_heal"),
            ("reachability-receiver-healed", "reachability_oracle"),
        ],
        Scenario::Channels | Scenario::Smoke => &[],
    };
    operations.iter().copied().collect()
}

fn validate_journal(journal: &[Value], expected: &BTreeMap<&str, &str>) -> Result<Vec<u64>> {
    let mut ids = BTreeSet::new();
    let mut sequences = Vec::new();
    for action in journal {
        let id = expect::string(action, "/id")?;
        ensure!(
            expected.contains_key(id),
            "unexpected operation in journal: {id}"
        );
        ensure!(ids.insert(id), "duplicate operation in journal: {id}");
        let phase = match id {
            "lost-probe" => "failed",
            "cancelled-probe" => "cancelled",
            _ => "succeeded",
        };
        ensure!(
            expect::string(action, "/phase")? == phase,
            "incorrect phase for {id}: {action}"
        );
        sequences.push(expect::integer(action, "/sequence")?);
    }
    ensure!(
        ids == expected.keys().copied().collect(),
        "journal omitted expected operations"
    );
    ensure!(
        sequences
            .iter()
            .copied()
            .eq(1..=u64::try_from(journal.len())?),
        "journal sequence has gaps, duplicates, or is out of order"
    );
    Ok(sequences)
}

pub(super) fn verify(
    context: &GateContext,
    client: &mut McpClient,
    state: &Materialized,
    scenario: Scenario,
    native_operations: &[String],
) -> Result<()> {
    let mut wanted = expected(scenario);
    for id in native_operations {
        ensure!(
            wanted.insert(id, "component_exec_live").is_none(),
            "duplicate expected operation: {id}"
        );
    }
    let runtime = kinds_by_operation(&action_kinds(context, &state.instance_key)?)?;
    ensure!(
        runtime
            .iter()
            .map(|(id, kind)| (id.as_str(), kind.as_str()))
            .collect::<BTreeMap<_, _>>()
            == wanted,
        "scenario did not create exactly its expected runtime actions: {runtime:?}"
    );
    let journal = crate::cell::journal(client, EXPERIMENT)?;
    let sequences = validate_journal(&journal, &wanted)?;
    client.call(
        "run_finish",
        json!({"request_id":"6161","run_id":EXPERIMENT}),
    )?;
    let evidence = crate::cell::export(context, INSTANCE)?;
    let replay = crate::cell::export(context, INSTANCE)?;
    ensure!(
        evidence == replay,
        "evidence export is not deterministic"
    );
    let bytes = expect::integer(&evidence, "/byte_length")?;
    let revisions = expect::array(&evidence, "/content/revisions")?;
    ensure!(
        expect::string(&evidence, "/media_type")?
            == "application/vnd.proofstorm.evidence.v1alpha2+json"
            && expect::string(&evidence, "/digest")?.starts_with("sha256:")
            && (1..=512 * 1024).contains(&bytes)
            && expect::string(&evidence, "/content/api_version")? == "proofstorm/evidence/v1alpha2"
            && revisions.iter().any(|revision| {
                revision["digest"] == state.revision_digest.as_str()
                    && revision["lock"]["digest"] == state.lock_digest.as_str()
            }),
        "evidence identity or size is invalid"
    );
    let exported = expect::array(&evidence, "/content/activity")?;
    let exported_sequences = exported
        .iter()
        .map(|a| expect::integer(a, "/sequence"))
        .collect::<Result<Vec<_>>>()?;
    ensure!(
        exported_sequences == sequences,
        "exported activity does not match the live journal"
    );
    let artifacts = expect::array(&evidence, "/content/artifacts")?
        .iter()
        .map(|a| expect::string(a, "/operation_id"))
        .collect::<Result<Vec<_>>>()?;
    let artifact_ids: BTreeSet<_> = artifacts.iter().copied().collect();
    let expected_artifacts: BTreeSet<_> = wanted
        .iter()
        .filter_map(|(id, kind)| {
            (kind.ends_with("_oracle") || native_operations.iter().any(|native| native == id))
                .then_some(*id)
        })
        .collect();
    ensure!(
        expected_artifacts.is_subset(&artifact_ids) && artifact_ids.len() == artifacts.len(),
        "exported artifacts are incomplete or duplicated"
    );
    let mut generated = evidence.clone();
    crate::native::omit_caller_material(&mut generated)?;
    let encoded = serde_json::to_string(&generated)?.to_lowercase();
    for forbidden in [
        "resource_name",
        "instance_key",
        "lnbcrt",
        "adapter_quote",
        "mnemonic",
    ] {
        ensure!(
            !encoded.contains(forbidden),
            "private or runtime-only material crossed evidence export: {forbidden}"
        );
    }
    // Native command source may name an invoice field while reading it inside
    // the component. Only results the caller asked to project may carry it.
    ensure!(
        !serde_json::to_string(&generated["content"]["artifacts"])?.contains("\"payment_request\""),
        "an invoice field crossed evidence export"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn journal_is_complete_unique_ordered_and_terminal() {
        let wanted = BTreeMap::from([("first", "component_start"), ("second", "component_stop")]);
        let valid = vec![
            json!({"id":"first","sequence":1,"phase":"succeeded"}),
            json!({"id":"second","sequence":2,"phase":"succeeded"}),
        ];
        assert!(validate_journal(&valid, &wanted).is_ok());
        assert!(validate_journal(&valid[..1], &wanted).is_err());
        for (field, value) in [
            ("id", json!("first")),
            ("sequence", json!(1)),
            ("phase", json!("running")),
        ] {
            let mut invalid = valid.clone();
            invalid[1][field] = value;
            assert!(validate_journal(&invalid, &wanted).is_err());
        }
    }
}
