//! Benchmark host activity reporting. Never grants teardown authority.
use anyhow::Result;
use serde_json::Value;

pub const POLICY: &str = "benchmark-shared-host-v1";

/// The ordinary rule, also reporting personal CLI configuration: benchmark
/// adapters keep their own isolated configuration.
pub fn verify(before: &Value, after: &Value, excluded: &Value) -> Result<Value> {
    super::verify_reporting(before, after, excluded, personal_configuration)
}

fn personal_configuration(file: &str) -> bool {
    [
        "/.codex/config.toml",
        "/.claude.json",
        "/.config/opencode/opencode.json",
        "/.kube/config",
    ]
    .iter()
    .any(|suffix| file.ends_with(suffix))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn resource(name: &str) -> Value {
        json!({"name":name,"owner":null,"cluster":"","created":"original"})
    }

    fn inventory() -> Value {
        json!({"format_version":2,
            "containers":{"orchard":resource("/orchard"),"protected":{"name":"/k3d-proofstorm-live-server","owner":"live","cluster":"proofstorm-live"}},
            "networks":{"orchard-net":resource("orchard-net")},
            "volumes":{"orchard-data":resource("orchard-data")},
            "configuration_sha256":{"/user/.codex/config.toml":"original","/checkout/state/proofstorm.sqlite3":"original"}})
    }

    #[test]
    fn unrelated_rebuilds_and_personal_settings_are_reported_without_mutation() {
        let before = inventory();
        let mut after = before.clone();
        after["containers"]
            .as_object_mut()
            .unwrap()
            .remove("orchard");
        after["containers"]["replacement"] = resource("/orchard");
        after["networks"].as_object_mut().unwrap().clear();
        after["volumes"]["orchard-data"]["created"] = json!("recreated");
        after["configuration_sha256"]["/user/.codex/config.toml"] = json!("new-model");
        let original = after.clone();
        assert_eq!(
            verify(&before, &after, &json!({})).unwrap(),
            json!({
            "containers":{"added":1,"removed":1,"changed":0},
            "networks":{"added":0,"removed":1,"changed":0},
            "volumes":{"added":0,"removed":0,"changed":1},
            "configuration_sha256":{"added":0,"removed":0,"changed":1}})
        );
        assert_eq!(after, original);
        // Outside benchmarks the Docker activity is still allowed, but personal
        // configuration is compared.
        assert!(super::super::verify_run(&before, &after, &json!({})).is_err());
        after["configuration_sha256"]["/user/.codex/config.toml"] = json!("original");
        assert_eq!(
            super::super::verify_run(&before, &after, &json!({})).unwrap(),
            json!({
            "containers":{"added":1,"removed":1,"changed":0},
            "networks":{"added":0,"removed":1,"changed":0},
            "volumes":{"added":0,"removed":0,"changed":1}})
        );
    }

    #[test]
    fn proofstorm_identity_checkout_state_and_cleanup_leaks_stay_strict() {
        let before = inventory();
        for kind in ["containers", "networks", "volumes"] {
            for (field, value) in [
                ("owner", "this-run"),
                ("cluster", "proofstorm-run"),
                ("name", "k3d-pst-legacy-images"),
            ] {
                let mut after = before.clone();
                after[kind]["leak"] = resource("new");
                after[kind]["leak"][field] = json!(value);
                assert!(verify(&before, &after, &json!({})).is_err());
            }
        }
        let mut after = before.clone();
        after["containers"]
            .as_object_mut()
            .unwrap()
            .remove("protected");
        assert!(verify(&before, &after, &json!({})).is_err());
        after["containers"]["protected"] = resource("renamed");
        assert!(verify(&before, &after, &json!({})).is_err());
        after = before.clone();
        after["configuration_sha256"]["/checkout/state/proofstorm.sqlite3"] = json!("changed");
        assert!(verify(&before, &after, &json!({})).is_err());
    }

    #[test]
    fn missing_ownership_and_unknown_inventories_cannot_gain_exemptions() {
        let before = inventory();
        for field in ["name", "owner", "cluster"] {
            let mut after = before.clone();
            after["containers"]["orchard"]
                .as_object_mut()
                .unwrap()
                .remove(field);
            assert!(verify(&before, &after, &json!({})).is_err());
        }
        assert!(verify(&json!({}), &before, &json!({})).is_err());
        assert!(verify(&before, &before, &json!({"protected":["owner"]})).is_err());
    }
}
